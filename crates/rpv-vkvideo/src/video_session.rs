//! Codec-independent ownership, image leases and ordered video submissions.
use crate::{
    CodecCaps, DeviceContext, GpuFrame, Lease,
    frame::Pool,
    resource::{Buffer, CommandPool, Image, Timeline, memory_type},
    vk_error,
};
use ash::vk::TaggedStructure;
use ash::{khr, vk};
use rpv_core::{Codec, ColorInfo, Error, Result};
use std::sync::{Arc, Mutex, atomic::Ordering};
pub(crate) fn profile<T>(caps: &CodecCaps, f: impl FnOnce(&vk::VideoProfileInfoKHR<'_>) -> T) -> T {
    let depth = if caps.bit_depth == 10 {
        vk::VideoComponentBitDepthFlagsKHR::TYPE_10
    } else {
        vk::VideoComponentBitDepthFlagsKHR::TYPE_8
    };
    let base = vk::VideoProfileInfoKHR::default()
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(depth)
        .chroma_bit_depth(depth);
    match caps.codec {
        Codec::H264 => {
            let mut codec = vk::VideoDecodeH264ProfileInfoKHR::default()
                .std_profile_idc(caps.profile)
                .picture_layout(caps.h264_layout);
            f(&base
                .video_codec_operation(vk::VideoCodecOperationFlagsKHR::DECODE_H264)
                .push(&mut codec))
        }
        Codec::Hevc => {
            let mut codec =
                vk::VideoDecodeH265ProfileInfoKHR::default().std_profile_idc(caps.profile);
            f(&base
                .video_codec_operation(vk::VideoCodecOperationFlagsKHR::DECODE_H265)
                .push(&mut codec))
        }
        Codec::Av1 => {
            let mut codec = vk::VideoDecodeAV1ProfileInfoKHR::default()
                .std_profile(caps.profile)
                .film_grain_support(false);
            f(&base
                .video_codec_operation(vk::VideoCodecOperationFlagsKHR::DECODE_AV1)
                .push(&mut codec))
        }
        Codec::Vp9 => {
            let mut codec = vk::VideoDecodeVP9ProfileInfoKHR::default().std_profile(caps.profile);
            f(&base
                .video_codec_operation(vk::VideoCodecOperationFlagsKHR::DECODE_VP9)
                .push(&mut codec))
        }
        _ => unreachable!("video session codec must have a native backend"),
    }
}
pub(crate) struct VideoSession {
    pub ctx: Arc<DeviceContext>,
    pub api: khr::video_queue::Device,
    decode: khr::video_decode_queue::Device,
    pub handle: vk::VideoSessionKHR,
    memory: Vec<vk::DeviceMemory>,
    pub parameters: vk::VideoSessionParametersKHR,
    pub caps: CodecCaps,
    extent: vk::Extent2D,
    pool: Pool,
    pub timeline: Arc<Timeline>,
    value: u64,
    commands: Option<CommandPool>,
    uncertain: bool,
    cmd: vk::CommandBuffer,
    query: vk::QueryPool,
    initialized: bool,
    pub slots: Vec<Option<GpuFrame>>,
}
impl VideoSession {
    pub fn new(ctx: &Arc<DeviceContext>, caps: CodecCaps, extent: vk::Extent2D) -> Result<Self> {
        #[cfg(test)]
        if FAILED_ALLOCATION.take() {
            return Err(vk_error(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
        }
        let extent = crate::resource::planar_extent(extent, caps.format)?;
        if extent.width > caps.max_extent.width || extent.height > caps.max_extent.height {
            return Err(Error::Unsupported(
                "padded decode extent exceeds device capabilities".into(),
            ));
        }
        let commands = CommandPool::new(ctx, ctx.decode.0)?;
        let cmd = commands.allocate(1)?[0];
        let timeline = Timeline::new(ctx)?;
        let mut s = Self {
            ctx: ctx.clone(),
            api: khr::video_queue::Device::load(&ctx.instance, &ctx.device),
            decode: khr::video_decode_queue::Device::load(&ctx.instance, &ctx.device),
            handle: vk::VideoSessionKHR::null(),
            memory: Vec::new(),
            parameters: vk::VideoSessionParametersKHR::null(),
            extent,
            caps: caps.clone(),
            pool: Arc::new(Mutex::new(Vec::new())),
            timeline,
            value: 0,
            commands: Some(commands),
            uncertain: false,
            cmd,
            query: vk::QueryPool::null(),
            initialized: false,
            slots: vec![None; caps.max_dpb_slots as usize],
        };
        s.handle = profile(&s.caps, |p| unsafe {
            s.api.create_video_session(
                &vk::VideoSessionCreateInfoKHR::default()
                    .queue_family_index(ctx.decode.0)
                    .video_profile(p)
                    .picture_format(s.caps.format)
                    .max_coded_extent(extent)
                    .reference_picture_format(s.caps.format)
                    .max_dpb_slots(s.caps.max_dpb_slots)
                    .max_active_reference_pictures(s.caps.max_active_refs)
                    .std_header_version(&s.caps.std_header_version),
                None,
            )
        })
        .map_err(vk_error)?;
        let n = unsafe { s.api.get_video_session_memory_requirements_len(s.handle) }
            .map_err(vk_error)?;
        let mut req = vec![vk::VideoSessionMemoryRequirementsKHR::default(); n];
        unsafe {
            s.api
                .get_video_session_memory_requirements(s.handle, &mut req)
        }
        .map_err(vk_error)?;
        for r in &req {
            let m = r.memory_requirements;
            let memory = unsafe {
                ctx.device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(m.size)
                        .memory_type_index(memory_type(
                            ctx,
                            m.memory_type_bits,
                            vk::MemoryPropertyFlags::empty(),
                        )?),
                    None,
                )
            }
            .map_err(vk_error)?;
            s.memory.push(memory);
        }
        let binds: Vec<_> = req
            .iter()
            .zip(&s.memory)
            .map(|(r, &m)| {
                vk::BindVideoSessionMemoryInfoKHR::default()
                    .memory_bind_index(r.memory_bind_index)
                    .memory(m)
                    .memory_size(r.memory_requirements.size)
            })
            .collect();
        unsafe { s.api.bind_video_session_memory(s.handle, &binds) }.map_err(vk_error)?;
        if ctx.requirements.query_status {
            s.query = profile(&s.caps, |p| {
                let mut p = *p;
                unsafe {
                    ctx.device.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::RESULT_STATUS_ONLY_KHR)
                            .query_count(1)
                            .extend(&mut p),
                        None,
                    )
                }
            })
            .map_err(vk_error)?;
        }
        Ok(s)
    }
    pub fn acquire(&self) -> Result<Arc<Image>> {
        let mut pool = self
            .pool
            .lock()
            .map_err(|_| Error::Invalid("image pool lock poisoned".into()))?;
        if let Some(image) = pool.iter().find(|i| {
            Arc::strong_count(i) == 1 && i.extent == self.extent && i.format == self.caps.format
        }) {
            return Ok(image.clone());
        }
        if !pool.is_empty() {
            return Err(Error::Invalid(
                "all video image leases are still in use".into(),
            ));
        }
        *pool = profile(&self.caps, |p| {
            // VP9 has no sequence maximum: reserve the device extent while bounding array residency.
            let layers = if self.caps.codec == Codec::Vp9 {
                32
            } else {
                64
            };
            Image::array(&self.ctx, self.extent, self.caps.format, p, layers)
        })?;
        Ok(pool[0].clone())
    }
    pub fn wait(&self) -> Result<()> {
        self.timeline.wait(self.value)
    }
    pub fn submit(
        &mut self,
        info: &vk::VideoDecodeInfoKHR<'_>,
        bound: &[vk::VideoReferenceSlotInfoKHR<'_>],
        image: &Arc<Image>,
        buffer: Buffer,
    ) -> Result<bool> {
        self.submit_reusing(info, bound, image, buffer)
            .map(|(successful, _buffer)| successful)
    }
    /// Return the bitstream only after its GPU readers have completed.
    pub fn submit_reusing(
        &mut self,
        info: &vk::VideoDecodeInfoKHR<'_>,
        bound: &[vk::VideoReferenceSlotInfoKHR<'_>],
        image: &Arc<Image>,
        buffer: Buffer,
    ) -> Result<(bool, Buffer)> {
        let ctx = &self.ctx;
        unsafe {
            ctx.device
                .reset_command_pool(
                    self.commands.as_ref().unwrap().handle,
                    vk::CommandPoolResetFlags::empty(),
                )
                .map_err(vk_error)?;
            ctx.device
                .begin_command_buffer(
                    self.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)?;
            let barriers = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::VIDEO_DECODE_KHR)
                .src_access_mask(vk::AccessFlags2::VIDEO_DECODE_WRITE_KHR)
                .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_DECODE_KHR)
                .dst_access_mask(
                    vk::AccessFlags2::VIDEO_DECODE_READ_KHR
                        | vk::AccessFlags2::VIDEO_DECODE_WRITE_KHR,
                )];
            ctx.device.cmd_pipeline_barrier2(
                self.cmd,
                &vk::DependencyInfo::default().memory_barriers(&barriers),
            );
            if !image.initialized.load(Ordering::Acquire) {
                let barrier = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_DECODE_KHR)
                    .dst_access_mask(vk::AccessFlags2::VIDEO_DECODE_WRITE_KHR)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(image.handle)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_array_layer(image.layer)
                            .level_count(1)
                            .layer_count(1),
                    )];
                ctx.device.cmd_pipeline_barrier2(
                    self.cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&barrier),
                );
            }
            if self.query != vk::QueryPool::null() {
                ctx.device.cmd_reset_query_pool(self.cmd, self.query, 0, 1);
            }
            self.api.cmd_begin_video_coding(
                self.cmd,
                &vk::VideoBeginCodingInfoKHR::default()
                    .video_session(self.handle)
                    .video_session_parameters(self.parameters)
                    .reference_slots(bound),
            );
            if !self.initialized {
                self.api.cmd_control_video_coding(
                    self.cmd,
                    &vk::VideoCodingControlInfoKHR::default()
                        .flags(vk::VideoCodingControlFlagsKHR::RESET),
                );
            }
            if self.query != vk::QueryPool::null() {
                ctx.device
                    .cmd_begin_query(self.cmd, self.query, 0, vk::QueryControlFlags::empty());
            }
            self.decode.cmd_decode_video(self.cmd, info);
            if self.query != vk::QueryPool::null() {
                ctx.device.cmd_end_query(self.cmd, self.query, 0);
            }
            self.api
                .cmd_end_video_coding(self.cmd, &vk::VideoEndCodingInfoKHR::default());
            ctx.device.end_command_buffer(self.cmd).map_err(vk_error)?;
        }
        let next = self.value + 1;
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(self.cmd)];
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline.handle)
            .value(next)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submitted = {
            let _lock = ctx
                .submit_lock
                .lock()
                .map_err(|_| Error::Invalid("submit lock poisoned".into()))?;
            unsafe {
                ctx.device.queue_submit2(
                    ctx.decode.1,
                    &[vk::SubmitInfo2::default()
                        .command_buffer_infos(&commands)
                        .signal_semaphore_infos(&signals)],
                    vk::Fence::null(),
                )
            }
            .map_err(vk_error)
        };
        if let Err(e) = submitted {
            self.uncertain = true;
            std::mem::forget(buffer);
            return Err(e);
        }

        self.value = next;
        // Keep the command buffer, bitstream and all reference images alive through completion.
        if let Err(e) = self.timeline.wait(next) {
            self.uncertain = true;
            std::mem::forget(buffer);
            return Err(e);
        }
        image.initialized.store(true, Ordering::Release);
        self.initialized = true;
        let mut successful = true;
        if self.query != vk::QueryPool::null() {
            let mut status = [0i32];
            unsafe {
                ctx.device.get_query_pool_results(
                    self.query,
                    0,
                    &mut status,
                    vk::QueryResultFlags::WAIT | vk::QueryResultFlags::WITH_STATUS_KHR,
                )
            }
            .map_err(vk_error)?;
            successful = status[0] > 0;
        }
        #[cfg(test)]
        {
            successful &= !FAILED_QUERY.take();
        }
        Ok((successful, buffer))
    }
    pub fn frame(
        &self,
        image: Arc<Image>,
        pts: i64,
        width: u32,
        height: u32,
        color: ColorInfo,
        crop: [u32; 2],
    ) -> GpuFrame {
        GpuFrame {
            identity: rpv_core::next_picture_id(),
            pts,
            width,
            height,
            format: self.caps.format,
            color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, self.value),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop,
            metadata: Box::new(rpv_core::VideoMetadata::legacy(
                color,
                if self.caps.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
                    8
                } else {
                    10
                },
            )),
        }
    }
    pub fn reset(&mut self) {
        self.slots.fill(None);
        self.initialized = false;
    }
}
impl Drop for VideoSession {
    fn drop(&mut self) {
        if self.uncertain || self.timeline.wait(self.value).is_err() {
            // A failed wait does not prove completion: retain every object the queue may still use.
            std::mem::forget(self.pool.clone());
            std::mem::forget(self.timeline.clone());
            std::mem::forget(self.commands.take());
            return;
        }
        unsafe {
            self.ctx.device.destroy_query_pool(self.query, None);
            self.api
                .destroy_video_session_parameters(self.parameters, None);
            self.api.destroy_video_session(self.handle, None);
            for m in self.memory.drain(..) {
                self.ctx.device.free_memory(m, None);
            }
        }
    }
}

// Fault injection replaces only the native result, after known-good work has completed.
#[cfg(test)]
std::thread_local! {
    pub(crate) static FAILED_QUERY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAILED_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
