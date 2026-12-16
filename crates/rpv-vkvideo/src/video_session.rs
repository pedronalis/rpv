//! Codec-independent ownership, image leases and ordered video submissions.
use crate::{
    CodecCaps, DeviceContext, GpuFrame, Lease,
    frame::Pool,
    resource::{Buffer, CommandPool, Image, SizedPool, Timeline, memory_type},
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
const RING_LEN: usize = 4;

struct RingSlot {
    cmd: vk::CommandBuffer,
    value: u64,
    bitstream: Option<Buffer>,
    kept_images: Vec<Arc<Image>>,
    query_idx: u32,
    checked: bool,
}

/// Right-sizes the DPB image array to the stream's actual reference depth plus downstream
/// headroom (`sync_channel(6)` + `pending(6)` + `current` + `FRAMES_IN_FLIGHT = 2` + decode target),
/// avoiding 64-layer (~1.6 GiB at 4K 10-bit) allocations without starving playback leases.
pub(crate) fn dpb_pool_layers(codec: Codec, sps_dpb: Option<u32>) -> u32 {
    match codec {
        Codec::H264 | Codec::Hevc => sps_dpb.unwrap_or(16).saturating_add(16).clamp(20, 32),
        Codec::Av1 | Codec::Vp9 => 22,
        _ => 20,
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
    pool_layers: u32,
    pool: Pool,
    pub timeline: Arc<Timeline>,
    value: u64,
    commands: Option<CommandPool>,
    uncertain: bool,
    ring: Vec<RingSlot>,
    next_slot: usize,
    bitstreams: SizedPool<Buffer>,
    query: vk::QueryPool,
    initialized: bool,
    pub slots: Vec<Option<GpuFrame>>,
}

fn read_query_result(device: &ash::Device, query: vk::QueryPool, idx: u32) -> Result<bool> {
    if query == vk::QueryPool::null() {
        return Ok(true);
    }
    let mut status = [0i32];
    unsafe {
        device.get_query_pool_results(
            query,
            idx,
            &mut status,
            vk::QueryResultFlags::WAIT | vk::QueryResultFlags::WITH_STATUS_KHR,
        )
    }
    .map_err(vk_error)?;
    Ok(status[0] > 0)
}

impl VideoSession {
    pub fn new(
        ctx: &Arc<DeviceContext>,
        caps: CodecCaps,
        extent: vk::Extent2D,
        pool_layers: u32,
    ) -> Result<Self> {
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
        let ring = commands
            .allocate(RING_LEN as u32)?
            .into_iter()
            .enumerate()
            .map(|(i, cmd)| RingSlot {
                cmd,
                value: 0,
                bitstream: None,
                kept_images: Vec::new(),
                query_idx: i as u32,
                checked: true,
            })
            .collect();
        let timeline = Timeline::new(ctx)?;
        let mut s = Self {
            ctx: ctx.clone(),
            api: khr::video_queue::Device::load(&ctx.instance, &ctx.device),
            decode: khr::video_decode_queue::Device::load(&ctx.instance, &ctx.device),
            handle: vk::VideoSessionKHR::null(),
            memory: Vec::new(),
            parameters: vk::VideoSessionParametersKHR::null(),
            extent,
            pool_layers: pool_layers.max(1),
            caps: caps.clone(),
            pool: Arc::new(Mutex::new(Vec::new())),
            timeline,
            value: 0,
            commands: Some(commands),
            uncertain: false,
            ring,
            next_slot: 0,
            bitstreams: SizedPool::new(RING_LEN),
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
                            .query_count(RING_LEN as u32)
                            .extend(&mut p),
                        None,
                    )
                }
            })
            .map_err(vk_error)?;
        }
        Ok(s)
    }
    fn reclaim_completed(&mut self) -> Result<bool> {
        if self.uncertain {
            return Ok(true);
        }
        let reached = unsafe {
            self.ctx
                .device
                .get_semaphore_counter_value(self.timeline.handle)
        }
        .map_err(vk_error)?;
        let mut ok = true;
        let device = &self.ctx.device;
        let query = self.query;
        for slot in &mut self.ring {
            if slot.value > 0 && slot.value <= reached {
                if !slot.checked {
                    ok &= read_query_result(device, query, slot.query_idx)?;
                    slot.checked = true;
                }
                if let Some(buf) = slot.bitstream.take() {
                    self.bitstreams.recycle(buf, |b| b.size);
                }
                slot.kept_images.clear();
            }
        }
        Ok(ok)
    }
    pub fn acquire(&mut self) -> Result<Arc<Image>> {
        self.reclaim_completed()?;
        let mut external_waits = 0u32;
        loop {
            let oldest_in_flight = {
                let mut pool = self
                    .pool
                    .lock()
                    .map_err(|_| Error::Invalid("image pool lock poisoned".into()))?;
                if let Some(image) = pool.iter().find(|i| {
                    Arc::strong_count(i) == 1
                        && i.extent == self.extent
                        && i.format == self.caps.format
                }) {
                    return Ok(image.clone());
                }
                if pool.is_empty() {
                    *pool = profile(&self.caps, |p| {
                        Image::array(
                            &self.ctx,
                            self.extent,
                            self.caps.format,
                            p,
                            self.pool_layers,
                        )
                    })?;
                    return Ok(pool[0].clone());
                }
                self.ring
                    .iter()
                    .filter(|s| s.value > 0 && !s.kept_images.is_empty())
                    .map(|s| s.value)
                    .min()
            };
            let Some(wait_val) = oldest_in_flight else {
                // Transient downstream backpressure (presenter/interpolation still retiring a
                // frame): wait briefly on this background decode thread before discarding a packet.
                if external_waits < 150 {
                    external_waits += 1;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                return Err(Error::Invalid(
                    "all video image leases are still in use".into(),
                ));
            };
            external_waits = 0;
            self.timeline
                .wait(wait_val)
                .inspect_err(|_| self.uncertain = true)?;
            self.reclaim_completed()?;
        }
    }
    pub fn pool_layers(&self) -> u32 {
        self.pool_layers
    }
    pub fn wait(&self) -> Result<()> {
        self.timeline.wait(self.value)
    }
    /// Allocates or reuses a power-of-2 bitstream staging buffer aligned to `caps`.
    pub fn prepare_bitstream(&mut self, data: &[u8]) -> Result<(Buffer, u64)> {
        let align = self.caps.bitstream_size_alignment.max(1);
        let size = (data.len() as u64).next_multiple_of(align);
        let alloc_size = size
            .max(256 * 1024)
            .checked_next_power_of_two()
            .unwrap_or(size)
            .next_multiple_of(align);
        let caps = &self.caps;
        let ctx = &self.ctx;
        let buffer = self.bitstreams.take_or_create(
            size,
            |b| b.size,
            || {
                profile(caps, |pr| {
                    Buffer::new(
                        ctx,
                        alloc_size,
                        vk::BufferUsageFlags::VIDEO_DECODE_SRC_KHR,
                        Some(pr),
                    )
                })
            },
        )?;
        buffer.write_padded(data, size as usize)?;
        Ok((buffer, size))
    }
    /// Submits a decode asynchronously on a 4-slot command ring and recycles finished bitstreams.
    pub fn submit(
        &mut self,
        info: &vk::VideoDecodeInfoKHR<'_>,
        bound: &[vk::VideoReferenceSlotInfoKHR<'_>],
        image: &Arc<Image>,
        buffer: Buffer,
    ) -> Result<bool> {
        let mut successful = self.reclaim_completed()?;
        let idx = self.next_slot;
        self.next_slot = (idx + 1) % RING_LEN;
        if self.ring[idx].value > 0 && !self.ring[idx].checked {
            self.timeline
                .wait(self.ring[idx].value)
                .inspect_err(|_| self.uncertain = true)?;
            successful &= read_query_result(&self.ctx.device, self.query, idx as u32)?;
            self.ring[idx].checked = true;
        }
        if let Some(old_buf) = self.ring[idx].bitstream.take() {
            self.bitstreams.recycle(old_buf, |b| b.size);
        }
        self.ring[idx].kept_images.clear();
        let cmd = self.ring[idx].cmd;
        let query_idx = self.ring[idx].query_idx;
        let ctx = &self.ctx;
        unsafe {
            ctx.device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error)?;
            ctx.device
                .begin_command_buffer(
                    cmd,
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
                cmd,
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
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&barrier),
                );
            }
            if self.query != vk::QueryPool::null() {
                ctx.device
                    .cmd_reset_query_pool(cmd, self.query, query_idx, 1);
            }
            self.api.cmd_begin_video_coding(
                cmd,
                &vk::VideoBeginCodingInfoKHR::default()
                    .video_session(self.handle)
                    .video_session_parameters(self.parameters)
                    .reference_slots(bound),
            );
            if !self.initialized {
                self.api.cmd_control_video_coding(
                    cmd,
                    &vk::VideoCodingControlInfoKHR::default()
                        .flags(vk::VideoCodingControlFlagsKHR::RESET),
                );
            }
            if self.query != vk::QueryPool::null() {
                ctx.device.cmd_begin_query(
                    cmd,
                    self.query,
                    query_idx,
                    vk::QueryControlFlags::empty(),
                );
            }
            self.decode.cmd_decode_video(cmd, info);
            if self.query != vk::QueryPool::null() {
                ctx.device.cmd_end_query(cmd, self.query, query_idx);
            }
            self.api
                .cmd_end_video_coding(cmd, &vk::VideoEndCodingInfoKHR::default());
            ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let next = self.value + 1;
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline.handle)
            .value(next)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submitted = {
            let _lock = ctx.lock_queue(ctx.decode.1);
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
        image.initialized.store(true, Ordering::Release);
        self.initialized = true;
        self.ring[idx].value = next;
        self.ring[idx].checked = false;
        self.ring[idx].bitstream = Some(buffer);
        let kept = &mut self.ring[idx].kept_images;
        kept.clear();
        kept.push(image.clone());
        kept.extend(self.slots.iter().flatten().map(|f| f.lease.image.clone()));
        #[cfg(test)]
        {
            successful &= !FAILED_QUERY.take();
        }
        Ok(successful)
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
        if self.timeline.wait(self.value).is_err() {
            // Do not free resources still potentially referenced by the video decode queue.
            self.uncertain = true;
            for slot in &mut self.ring {
                std::mem::forget(slot.bitstream.take());
                std::mem::forget(std::mem::take(&mut slot.kept_images));
            }
            for frame in &mut self.slots {
                std::mem::forget(frame.take());
            }
            self.initialized = false;
            return;
        }
        for slot in &mut self.ring {
            slot.value = 0;
            slot.checked = true;
            if let Some(buf) = slot.bitstream.take() {
                self.bitstreams.recycle(buf, |b| b.size);
            }
            slot.kept_images.clear();
        }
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
            std::mem::forget(std::mem::take(&mut self.ring));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpb_pool_layers_right_sizes_by_codec_and_sps_depth() {
        assert_eq!(dpb_pool_layers(Codec::H264, Some(1)), 20);
        assert_eq!(dpb_pool_layers(Codec::H264, Some(4)), 20);
        assert_eq!(dpb_pool_layers(Codec::Hevc, Some(8)), 24);
        assert_eq!(dpb_pool_layers(Codec::Hevc, Some(12)), 28);
        assert_eq!(dpb_pool_layers(Codec::Hevc, Some(16)), 32);
        assert_eq!(dpb_pool_layers(Codec::H264, Some(20)), 32);
        assert_eq!(dpb_pool_layers(Codec::Av1, None), 22);
        assert_eq!(dpb_pool_layers(Codec::Vp9, None), 22);
    }
}
