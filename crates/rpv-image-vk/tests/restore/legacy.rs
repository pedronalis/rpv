use super::*;

// Frozen 9390150 encode pass/ABI, including runtime transfer branches and precision.
// Test-owned: production stays free of legacy paths.
pub(super) struct Legacy {
    ctx: Arc<Device>,
    _params: Buffer,
    pub image: Image,
    layout: vk::PipelineLayout,
    descriptor: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    pipeline: vk::Pipeline,
    extent: [u32; 2],
}
impl Legacy {
    pub(super) fn new(ctx: Arc<Device>, p: &Pipeline, enabled: bool, seed: u64) -> Self {
        let s = p.settings();
        assert_eq!(s.target.transfer, rpv_image::OutputTransfer::Bt1886);
        assert_eq!(s.target.bit_depth, 8);
        let mut words = [0_u32; 320];
        words[11] = seed as u32;
        words[12] = (seed >> 32) as u32;
        words[256 + 22] = (s.target.black_nits as f32).to_bits();
        words[256 + 23] = (s.target.peak_nits as f32).to_bits();
        words[256 + 21] = 1886;
        words[15] = 8;
        words[14] = u32::from(s.dither);
        words[39] = u32::from(enabled);
        words[40] = 1;
        words[41] = (2.0_f32 / 255.0).to_bits();
        words[42] = 0.5_f32.to_bits();
        words[43..45].copy_from_slice(&s.canvas);
        let params = Buffer::new(ctx.clone(), words.len() as u64 * 4);
        params.write(
            &words
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let image = Image::new(ctx.clone(), s.canvas, vk::Format::R8G8B8A8_UNORM);
        unsafe {
            let d = &ctx.device;
            let bindings: Vec<_> = (0..10)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_count(1)
                        .descriptor_type(match i {
                            0 | 6..=9 => vk::DescriptorType::STORAGE_BUFFER,
                            5 => vk::DescriptorType::STORAGE_IMAGE,
                            _ => vk::DescriptorType::SAMPLED_IMAGE,
                        })
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let descriptor = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .unwrap();
            let layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[descriptor])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(16)]),
                    None,
                )
                .unwrap();
            let sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(5),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(4),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1),
            ];
            let pool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )
                .unwrap();
            let set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&[descriptor]),
                )
                .unwrap()[0];
            for binding in &bindings {
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding.binding)
                    .descriptor_type(binding.descriptor_type);
                if binding.descriptor_type == vk::DescriptorType::STORAGE_BUFFER {
                    d.update_descriptor_sets(
                        &[write.buffer_info(&[vk::DescriptorBufferInfo::default()
                            .buffer(params.handle)
                            .range(params.size)])],
                        &[],
                    );
                } else {
                    let view = if binding.binding == 5 {
                        image.view
                    } else {
                        p.linear().1
                    };
                    d.update_descriptor_sets(
                        &[write.image_info(&[vk::DescriptorImageInfo::default()
                            .image_view(view)
                            .image_layout(vk::ImageLayout::GENERAL)])],
                        &[],
                    );
                }
            }
            let bytes = include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-legacy-restore-oracle.spv"
            ));
            let code = ash::util::read_spv(&mut std::io::Cursor::new(bytes)).unwrap();
            let shader = d
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
                .unwrap();
            let pipeline = d
                .create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default()
                        .layout(layout)
                        .stage(
                            vk::PipelineShaderStageCreateInfo::default()
                                .stage(vk::ShaderStageFlags::COMPUTE)
                                .module(shader)
                                .name(c"main"),
                        )],
                    None,
                )
                .unwrap()[0];
            d.destroy_shader_module(shader, None);
            Self {
                ctx,
                _params: params,
                image,
                layout,
                descriptor,
                pool,
                set,
                pipeline,
                extent: s.canvas,
            }
        }
    }
    pub(super) unsafe fn record(&self, cb: vk::CommandBuffer) {
        unsafe {
            let d = &self.ctx.device;
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default()
                    .image_memory_barriers(&[vk::ImageMemoryBarrier2::default()
                        .image(self.image.handle)
                        .subresource_range(range())
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(
                            vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE,
                        )])
                    .memory_barriers(&[vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_READ)]),
            );
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            d.cmd_push_constants(
                cb,
                self.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                &[4, self.extent[0], self.extent[1], 0]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<_>>(),
            );
            d.cmd_dispatch(
                cb,
                self.extent[0].div_ceil(8),
                self.extent[1].div_ceil(8),
                1,
            );
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ)]),
            );
        }
    }
}
impl Drop for Legacy {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.descriptor, None);
        }
    }
}
