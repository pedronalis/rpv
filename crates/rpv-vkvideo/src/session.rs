//! Owned H.264 video session. Submission lifetimes end only after timeline completion.
use crate::{
    CodecCaps, DeviceContext, GpuFrame, Lease,
    frame::Pool,
    resource::{Buffer, CommandPool, Image, Timeline, memory_type},
    validate::{self, Limits},
    vk_error,
};
use ash::vk::TaggedStructure;
use ash::{khr, vk};
use rpv_core::{ColorInfo, Error, Result};
use rpv_h264::{Params, Picture};
use std::sync::{Arc, Mutex, atomic::Ordering};

pub(crate) const MAX_BITSTREAM: usize = 64 * 1024 * 1024;
pub(crate) fn profile<T>(caps: &CodecCaps, f: impl FnOnce(&vk::VideoProfileInfoKHR<'_>) -> T) -> T {
    let mut h264 = vk::VideoDecodeH264ProfileInfoKHR::default()
        .std_profile_idc(caps.profile)
        .picture_layout(caps.h264_layout);
    let p = vk::VideoProfileInfoKHR::default()
        .video_codec_operation(vk::VideoCodecOperationFlagsKHR::DECODE_H264)
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .push(&mut h264);
    f(&p)
}
pub(crate) fn capabilities(ctx: &DeviceContext, p: &Params) -> Result<CodecCaps> {
    validate::h264_params(p)?;
    if !ctx.requirements.unified_layouts {
        return Err(Error::Unsupported(
            "shared video image requires unifiedImageLayoutsVideo".into(),
        ));
    }
    let c = ctx
        .requirements
        .codecs
        .iter()
        .find(|c| {
            c.codec == rpv_core::Codec::H264
                && c.profile == p.sps.profile
                && c.bit_depth == 8
                && c.coincide
        })
        .cloned()
        .ok_or_else(|| Error::Unsupported("H.264 profile unavailable".into()))?;
    if !p.sps.frame_only
        && !c
            .h264_layout
            .contains(vk::VideoDecodeH264PictureLayoutFlagsKHR::INTERLACED_INTERLEAVED_LINES)
    {
        return Err(Error::Unsupported(
            "H.264 interlaced layout unavailable".into(),
        ));
    }
    let e = extent(p);
    if e.width < c.min_extent.width
        || e.height < c.min_extent.height
        || e.width > c.max_extent.width
        || e.height > c.max_extent.height
        || p.sps.max_refs as u32 > c.max_active_refs
    {
        return Err(Error::Unsupported(
            "H.264 dimensions or reference count exceed capabilities".into(),
        ));
    }
    Ok(c)
}
pub(crate) fn extent(p: &Params) -> vk::Extent2D {
    vk::Extent2D {
        width: p.sps.width_mbs * 16,
        height: p.sps.height_map_units * 16 * if p.sps.frame_only { 1 } else { 2 },
    }
}
pub(crate) struct Session {
    ctx: Arc<DeviceContext>,
    api: khr::video_queue::Device,
    decode: khr::video_decode_queue::Device,
    handle: vk::VideoSessionKHR,
    memory: Vec<vk::DeviceMemory>,
    parameters: vk::VideoSessionParametersKHR,
    pub params: Params,
    pub caps: CodecCaps,
    pool: Pool,
    timeline: Arc<Timeline>,
    value: u64,
    commands: Option<CommandPool>,
    uncertain: bool,
    cmd: vk::CommandBuffer,
    query: vk::QueryPool,
    initialized: bool,
    pub slots: Vec<Option<GpuFrame>>,
}
impl Session {
    pub fn new(ctx: &Arc<DeviceContext>, params: Params) -> Result<Self> {
        let caps = capabilities(ctx, &params)?;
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
            params,
            caps,
            pool: Arc::new(Mutex::new(Vec::new())),
            timeline,
            value: 0,
            commands: Some(commands),
            uncertain: false,
            cmd,
            query: vk::QueryPool::null(),
            initialized: false,
            slots: vec![None; 17],
        };
        s.handle = profile(&s.caps, |p| unsafe {
            s.api.create_video_session(
                &vk::VideoSessionCreateInfoKHR::default()
                    .queue_family_index(ctx.decode.0)
                    .video_profile(p)
                    .picture_format(s.caps.format)
                    .max_coded_extent(extent(&s.params))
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
        s.set_params(s.params.clone())?;
        Ok(s)
    }
    pub fn set_params(&mut self, params: Params) -> Result<()> {
        let caps = capabilities(&self.ctx, &params)?;
        if extent(&params) != extent(&self.params) || caps.profile != self.caps.profile {
            if self.slots.iter().any(Option::is_some) {
                return Err(Error::Invalid(
                    "H.264 coded format changed with live DPB slots".into(),
                ));
            }
            let replacement = Self::new(&self.ctx, params)?;
            *self = replacement;
            return Ok(());
        }
        self.timeline.wait(self.value)?;
        let handle = params
            .with_std(|sps, pps| {
                let a = [*sps];
                let b = [*pps];
                let add = vk::VideoDecodeH264SessionParametersAddInfoKHR::default()
                    .std_sp_ss(&a)
                    .std_pp_ss(&b);
                let mut codec = vk::VideoDecodeH264SessionParametersCreateInfoKHR::default()
                    .max_std_sps_count(1)
                    .max_std_pps_count(1)
                    .parameters_add_info(&add);
                unsafe {
                    self.api.create_video_session_parameters(
                        &vk::VideoSessionParametersCreateInfoKHR::default()
                            .video_session(self.handle)
                            .push(&mut codec),
                        None,
                    )
                }
            })
            .map_err(vk_error)?;
        unsafe {
            self.api
                .destroy_video_session_parameters(self.parameters, None);
        }
        self.parameters = handle;
        self.params = params;
        Ok(())
    }
    fn acquire(&self) -> Result<Arc<Image>> {
        let mut pool = self
            .pool
            .lock()
            .map_err(|_| Error::Invalid("image pool lock poisoned".into()))?;
        if let Some(image) = pool.iter().find(|i| {
            Arc::strong_count(i) == 1
                && i.extent == extent(&self.params)
                && i.format == self.caps.format
        }) {
            return Ok(image.clone());
        }
        if !pool.is_empty() {
            return Err(Error::Invalid(
                "all video image leases are still in use".into(),
            ));
        }
        *pool = profile(&self.caps, |p| {
            Image::array(&self.ctx, extent(&self.params), self.caps.format, p, 64)
        })?;
        Ok(pool[0].clone())
    }

    pub fn picture(&mut self, p: &Picture) -> Result<bool> {
        let live: Vec<_> = self.slots.iter().map(Option::is_some).collect();
        validate::h264_picture(
            p,
            &Limits {
                bytes: MAX_BITSTREAM,
                slots: self.caps.max_dpb_slots,
                refs: self.caps.max_active_refs,
            },
            &live,
            &self.params,
        )?;
        if p.missing {
            let original = self.params.clone();
            let mut temporary = original.clone();
            Arc::make_mut(&mut temporary.pps).entropy = false;
            let generated = crate::missing::materialize(&temporary, p)?;
            if original.pps.entropy {
                self.set_params(temporary)?;
            }
            let result = self.picture(&generated);
            if original.pps.entropy {
                self.set_params(original)?;
            }
            return result;
        }
        let ctx = &self.ctx;
        let image = if p.header.flags.field_pic_flag() != 0
            && p.header.flags.complementary_field_pair() != 0
        {
            self.slots
                .get(p.slot as usize)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Invalid("complementary field without first field".into()))?
                .lease
                .image
                .clone()
        } else {
            self.acquire()?
        };
        let dst = image.resource();
        let size =
            (p.bitstream.len() as u64).next_multiple_of(self.caps.bitstream_size_alignment.max(1));
        let buffer = profile(&self.caps, |pr| {
            Buffer::new(
                ctx,
                size,
                vk::BufferUsageFlags::VIDEO_DECODE_SRC_KHR,
                Some(pr),
            )
        })?;
        buffer.write(&p.bitstream)?;
        let resources: Vec<_> = p
            .references
            .iter()
            .map(|(i, _)| {
                self.slots[*i as usize]
                    .as_ref()
                    .unwrap()
                    .lease
                    .image
                    .resource()
            })
            .collect();
        let mut infos: Vec<_> = p
            .references
            .iter()
            .map(|(_, r)| vk::VideoDecodeH264DpbSlotInfoKHR::default().std_reference_info(r))
            .collect();
        let references: Vec<_> = p
            .references
            .iter()
            .zip(&resources)
            .zip(&mut infos)
            .map(|(((i, _), r), n)| {
                vk::VideoReferenceSlotInfoKHR::default()
                    .slot_index(*i as i32)
                    .picture_resource(r)
                    .push(n)
            })
            .collect();
        let mut bound = references.clone();
        if !resources
            .iter()
            .any(|r| r.image_view_binding == dst.image_view_binding)
        {
            bound.push(
                vk::VideoReferenceSlotInfoKHR::default()
                    .slot_index(-1)
                    .picture_resource(&dst),
            );
        }
        let mut flags = vk::native::StdVideoDecodeH264ReferenceInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: vk::native::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        };
        flags.set_used_for_long_term_reference(0);
        if p.header.flags.field_pic_flag() != 0 {
            flags.set_top_field_flag((p.header.flags.bottom_field_flag() == 0) as u32);
            flags.set_bottom_field_flag(p.header.flags.bottom_field_flag());
        }
        let reference = vk::native::StdVideoDecodeH264ReferenceInfo {
            flags,
            FrameNum: p.header.frame_num,
            reserved: 0,
            PicOrderCnt: p.header.PicOrderCnt,
        };
        let mut dpb = vk::VideoDecodeH264DpbSlotInfoKHR::default().std_reference_info(&reference);
        let setup = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(p.slot as i32)
            .picture_resource(&dst)
            .push(&mut dpb);
        let mut h264 = vk::VideoDecodeH264PictureInfoKHR::default()
            .std_picture_info(&p.header)
            .slice_offsets(&p.offsets);
        let info = vk::VideoDecodeInfoKHR::default()
            .src_buffer(buffer.handle)
            .src_buffer_range(size)
            .dst_picture_resource(dst)
            .setup_reference_slot(&setup)
            .reference_slots(&references)
            .push(&mut h264);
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
                    .reference_slots(&bound),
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
            self.decode.cmd_decode_video(self.cmd, &info);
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
        let a = &self.params.sps;
        let color = a.vui.as_ref().map_or(
            ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            },
            |v| v.color,
        );
        self.slots[p.slot as usize] = Some(GpuFrame {
            pts: p.pts,
            width: a.width,
            height: a.height,
            format: self.caps.format,
            color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, next),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [a.crop[0] * 2, a.crop[2] * if a.frame_only { 2 } else { 4 }],
        });
        Ok(successful)
    }
    pub fn reset(&mut self) {
        self.slots.fill(None);
        self.initialized = false;
    }
}
impl Drop for Session {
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

#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    #[ignore = "creates video sessions for a resolution switch; no bitstream submission"]
    fn parameter_switch_recreates_an_empty_session_and_keeps_old_timeline_alive() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap();
        let params = rpv_h264::Parser::new(info)
            .unwrap()
            .initial_params()
            .unwrap();
        let ctx = Arc::new(DeviceContext::headless().unwrap());
        let mut s = Session::new(&ctx, params.clone()).unwrap();
        let old = s.timeline.clone();
        let mut changed = params;
        let a = Arc::make_mut(&mut changed.sps);
        a.width_mbs *= 2;
        a.width *= 2;
        a.level = 31;
        s.set_params(changed.clone()).unwrap();
        assert_eq!(extent(&s.params), extent(&changed));
        assert_ne!(s.timeline.handle, old.handle);
        old.wait(0).unwrap();
        assert!(s.slots.iter().all(Option::is_none));
    }
}
