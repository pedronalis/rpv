use super::*;

// Test-owned final pass: the production API and shader stay free of legacy paths.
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
        let mut words = [0_u32; 45];
        words[2] = seed as u32;
        words[3] = (seed >> 32) as u32;
        words[4] = (s.target.black_nits as f32).to_bits();
        words[5] = (s.target.peak_nits as f32).to_bits();
        words[6] = u32::from(s.dither);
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
            let bindings: Vec<_> = [
                vk::DescriptorType::STORAGE_BUFFER,
                vk::DescriptorType::SAMPLED_IMAGE,
                vk::DescriptorType::STORAGE_IMAGE,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i as u32)
                    .descriptor_type(t)
                    .descriptor_count(1)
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
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&[descriptor]),
                    None,
                )
                .unwrap();
            let sizes: Vec<_> = bindings
                .iter()
                .map(|b| {
                    vk::DescriptorPoolSize::default()
                        .ty(b.descriptor_type)
                        .descriptor_count(1)
                })
                .collect();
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
            d.update_descriptor_sets(
                &[
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&[vk::DescriptorBufferInfo::default()
                            .buffer(params.handle)
                            .range(params.size)]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&[vk::DescriptorImageInfo::default()
                            .image_view(p.linear().1)
                            .image_layout(vk::ImageLayout::GENERAL)]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                        .image_info(&[vk::DescriptorImageInfo::default()
                            .image_view(image.view)
                            .image_layout(vk::ImageLayout::GENERAL)]),
                ],
                &[],
            );
            let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/legacy-restore-oracle.spv"));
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
