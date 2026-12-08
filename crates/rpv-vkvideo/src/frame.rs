use crate::{
    resource::{Buffer, CommandPool, Image, Timeline},
    vk_error,
};
use ash::vk;
use rpv_core::{ColorInfo, Error, PixelFormat, Plane, Result, VideoFrame};
use std::sync::{Arc, Mutex};

pub(crate) type Pool = Arc<Mutex<Vec<Arc<Image>>>>;
/// Consumers retain the frame through completion of every command that reads its views.
/// The image becomes reusable when only its pool owns it.
#[derive(Clone)]
pub struct Lease {
    pub(crate) image: Arc<Image>,
    pub(crate) timeline: Arc<Timeline>,
    pub(crate) _pool: Pool,
}
#[derive(Clone)]
pub struct GpuFrame {
    pub(crate) identity: u64,
    pub pts: i64,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub color: ColorInfo,
    pub image: vk::Image,
    pub luma: vk::ImageView,
    pub chroma: vk::ImageView,
    pub ready: (vk::Semaphore, u64),
    pub lease: Lease,
    pub crop: [u32; 2],
    pub(crate) metadata: Box<rpv_core::VideoMetadata>,
}
impl GpuFrame {
    pub fn identity(&self) -> u64 {
        self.identity
    }
    pub fn extent(&self) -> [u32; 2] {
        let e = self.lease.image.extent;
        [e.width, e.height]
    }
    pub fn metadata(&self) -> rpv_core::VideoMetadata {
        *self.metadata
    }
    pub fn with_metadata(mut self, metadata: rpv_core::VideoMetadata) -> Self {
        self.metadata = Box::new(metadata);
        self
    }
    pub fn set_container_metadata(
        &mut self,
        metadata: Option<rpv_core::video_metadata::FrameMetadata>,
    ) {
        self.metadata.container = metadata;
    }
    pub fn set_cleanup_codec(&mut self, codec: Option<rpv_core::video_metadata::CleanupCodec>) {
        self.metadata.cleanup_codec = codec;
    }
    pub fn set_display_shape(&mut self, shape: Option<[u32; 2]>) {
        self.metadata.display_shape = shape;
    }
    pub fn set_rotation(&mut self, degrees: u16) {
        self.metadata.rotation = degrees;
    }
    /// Test-only readback; a device error fails the comparison rather than substituting pixels.
    pub fn download(&self) -> VideoFrame {
        self.try_download().expect("Vulkan frame download failed")
    }
    fn try_download(&self) -> Result<VideoFrame> {
        self.lease.timeline.wait(self.ready.1)?;
        let ctx = &self.lease.image.ctx;
        let bytes = if self.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            1usize
        } else {
            2
        };
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let y_size = w * h * bytes;
        let uv_offset = y_size.next_multiple_of(4);
        let uv_size = cw * ch * bytes * 2;
        let staging = Buffer::new(
            ctx,
            (uv_offset + uv_size) as u64,
            vk::BufferUsageFlags::TRANSFER_DST,
            None,
        )?;
        let pool = CommandPool::new(ctx, ctx.compute_family)?;
        let cmd = pool.allocate(1)?[0];
        let regions = [
            vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::PLANE_0)
                        .base_array_layer(self.lease.image.layer)
                        .layer_count(1),
                )
                .image_offset(vk::Offset3D {
                    x: self.crop[0] as i32,
                    y: self.crop[1] as i32,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                }),
            vk::BufferImageCopy::default()
                .buffer_offset(uv_offset as u64)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::PLANE_1)
                        .base_array_layer(self.lease.image.layer)
                        .layer_count(1),
                )
                .image_offset(vk::Offset3D {
                    x: (self.crop[0] / 2) as i32,
                    y: (self.crop[1] / 2) as i32,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: cw as u32,
                    height: ch as u32,
                    depth: 1,
                }),
        ];
        unsafe {
            ctx.device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)?;
            ctx.device.cmd_copy_image_to_buffer(
                cmd,
                self.image,
                vk::ImageLayout::GENERAL,
                staging.handle,
                &regions,
            );
            let host = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(staging.handle)
                .size(vk::WHOLE_SIZE)];
            ctx.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().buffer_memory_barriers(&host),
            );
            ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let waits = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.ready.0)
            .value(self.ready.1)
            .stage_mask(vk::PipelineStageFlags2::TRANSFER)];
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(&waits)
            .command_buffer_infos(&commands);
        let fence = unsafe {
            ctx.device
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .map_err(vk_error)?;
        let result = (|| {
            let lock = ctx
                .submit_lock
                .lock()
                .map_err(|_| Error::Invalid("Vulkan submit lock poisoned".into()))?;
            let queue = unsafe { ctx.device.get_device_queue(ctx.compute_family, 0) };
            let submitted =
                unsafe { ctx.device.queue_submit2(queue, &[submit], fence) }.map_err(vk_error);
            drop(lock);
            submitted?;
            unsafe { ctx.device.wait_for_fences(&[fence], true, 30_000_000_000) }.map_err(vk_error)
        })();
        if let Err(e) = result {
            // Keep the transfer's resources alive when submission/completion is uncertain.
            std::mem::forget(staging);
            std::mem::forget(pool);
            std::mem::forget(self.lease.clone());
            return Err(e);
        }
        unsafe {
            ctx.device.destroy_fence(fence, None);
        }
        let packed = staging.read()?;
        let [y, u, v] = unpack(&packed, y_size, uv_offset, uv_size, bytes);
        Ok(VideoFrame::new(rpv_core::VideoFrameParts {
            pts: self.pts,
            width: self.width,
            height: self.height,
            format: if bytes == 1 {
                PixelFormat::Yuv420p
            } else {
                PixelFormat::Yuv420p10
            },
            color: self.color,
            planes: vec![
                Plane {
                    stride: w * bytes,
                    data: y,
                },
                Plane {
                    stride: cw * bytes,
                    data: u,
                },
                Plane {
                    stride: cw * bytes,
                    data: v,
                },
            ],
        })
        .with_metadata(self.metadata()))
    }
}

fn unpack(
    packed: &[u8],
    y_size: usize,
    uv_offset: usize,
    uv_size: usize,
    bytes: usize,
) -> [Vec<u8>; 3] {
    let mut y = packed[..y_size].to_vec();
    let mut u = vec![0; uv_size / 2];
    let mut v = vec![0; uv_size / 2];
    let uv = &packed[uv_offset..uv_offset + uv_size];
    if bytes == 2 {
        for sample in y.as_chunks_mut::<2>().0 {
            *sample = (u16::from_le_bytes(*sample) >> 6).to_le_bytes();
        }
        for ((pair, u), v) in uv
            .as_chunks::<4>()
            .0
            .iter()
            .zip(u.as_chunks_mut::<2>().0)
            .zip(v.as_chunks_mut::<2>().0)
        {
            u.copy_from_slice(&(u16::from_le_bytes([pair[0], pair[1]]) >> 6).to_le_bytes());
            v.copy_from_slice(&(u16::from_le_bytes([pair[2], pair[3]]) >> 6).to_le_bytes());
        }
    } else {
        for ((pair, u), v) in uv.as_chunks::<2>().0.iter().zip(&mut u).zip(&mut v) {
            *u = pair[0];
            *v = pair[1];
        }
    }
    [y, u, v]
}

#[cfg(test)]
mod tests {
    use super::unpack;
    #[test]
    fn download_unpacks_nv12_and_p010_without_padding_or_high_alignment_bits() {
        assert_eq!(
            unpack(&[7, 99, 99, 99, 11, 13], 1, 4, 2, 1),
            [vec![7], vec![11], vec![13]]
        );
        assert_eq!(
            unpack(&[64, 0, 128, 0, 192, 0, 0, 1, 0, 2, 192, 255], 4, 4, 8, 2),
            [vec![1, 0, 2, 0], vec![3, 0, 8, 0], vec![4, 0, 255, 3]]
        );
    }
}
