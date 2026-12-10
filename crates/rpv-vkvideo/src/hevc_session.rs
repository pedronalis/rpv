//! HEVC native parameter and picture chains, borrowing the common owned video session.
use crate::{
    CodecCaps, DeviceContext, hevc_validate,
    resource::Buffer,
    session::MAX_BITSTREAM,
    validate::Limits,
    video_session::{VideoSession, profile},
    vk_error,
};
use ash::{vk, vk::TaggedStructure};
use rpv_core::{Codec, ColorInfo, Error, Result};
use rpv_hevc::{Params, Picture};
use std::sync::Arc;
pub(crate) fn extent(p: &Params) -> vk::Extent2D {
    vk::Extent2D {
        width: p.sps.coded_width,
        height: p.sps.coded_height,
    }
}
pub(crate) fn capabilities(ctx: &DeviceContext, p: &Params) -> Result<CodecCaps> {
    hevc_validate::parameters(p)?;
    if !ctx.requirements.unified_layouts {
        return Err(Error::Unsupported(
            "shared video images require unifiedImageLayoutsVideo".into(),
        ));
    }
    let c = ctx
        .requirements
        .codecs
        .iter()
        .find(|c| {
            c.codec == Codec::Hevc
                && c.profile == p.sps.profile.general_profile_idc
                && c.bit_depth == p.sps.depth
                && c.coincide
        })
        .cloned()
        .ok_or_else(|| Error::Unsupported("HEVC profile or bit depth unavailable".into()))?;
    crate::validate::level(p.sps.profile.general_level_idc, c.max_level)?;
    let e = extent(p);
    let dpb = p.sps.dpb.max_dec_pic_buffering_minus1[p.sps.max_sub_layers as usize] as u32 + 1;
    if e.width < c.min_extent.width
        || e.height < c.min_extent.height
        || e.width > c.max_extent.width
        || e.height > c.max_extent.height
        || dpb > c.max_dpb_slots
    {
        return Err(Error::Unsupported(
            "HEVC dimensions or DPB exceed device capabilities".into(),
        ));
    }
    Ok(c)
}
pub(crate) struct Session {
    gpu: VideoSession,
    pub params: Params,
    bitstream: Option<Buffer>,
}
impl std::ops::Deref for Session {
    type Target = VideoSession;
    fn deref(&self) -> &Self::Target {
        &self.gpu
    }
}
impl std::ops::DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.gpu
    }
}
fn pool_layers(p: &Params) -> u32 {
    let dpb = p.sps.dpb.max_dec_pic_buffering_minus1[p.sps.max_sub_layers as usize] as u32 + 1;
    crate::video_session::dpb_pool_layers(Codec::Hevc, Some(dpb))
}
impl Session {
    pub fn new(ctx: &Arc<DeviceContext>, params: Params) -> Result<Self> {
        let caps = capabilities(ctx, &params)?;
        let gpu = VideoSession::new(ctx, caps, extent(&params), pool_layers(&params))?;
        let mut s = Self {
            gpu,
            params,
            bitstream: None,
        };
        s.set_params(s.params.clone())?;
        Ok(s)
    }
    pub fn set_params(&mut self, params: Params) -> Result<()> {
        let caps = capabilities(&self.ctx, &params)?;
        if extent(&params) != extent(&self.params)
            || caps.profile != self.caps.profile
            || caps.bit_depth != self.caps.bit_depth
            || pool_layers(&params) > self.pool_layers()
        {
            if self.slots.iter().any(Option::is_some) {
                return Err(Error::Invalid(
                    "HEVC format changed with live DPB slots".into(),
                ));
            }
            *self = Self::new(&self.ctx, params)?;
            return Ok(());
        }
        self.gpu.wait()?;
        let handle = params
            .with_std(|vps, sps, pps| {
                let (a, b, c) = ([*vps], [*sps], [*pps]);
                let add = vk::VideoDecodeH265SessionParametersAddInfoKHR::default()
                    .std_vp_ss(&a)
                    .std_sp_ss(&b)
                    .std_pp_ss(&c);
                let mut codec = vk::VideoDecodeH265SessionParametersCreateInfoKHR::default()
                    .max_std_vps_count(1)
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
    pub fn picture(&mut self, p: &Picture) -> Result<bool> {
        let live: Vec<_> = self.slots.iter().map(Option::is_some).collect();
        hevc_validate::picture(
            p,
            &Limits {
                bytes: MAX_BITSTREAM,
                slots: self.caps.max_dpb_slots,
                refs: self.caps.max_active_refs,
            },
            &live,
            &self.params,
        )?;
        let image = self.gpu.acquire()?;
        let dst = image.resource();
        let size =
            (p.bitstream.len() as u64).next_multiple_of(self.caps.bitstream_size_alignment.max(1));
        let buffer = crate::resource::reuse_sized(
            &mut self.bitstream,
            size,
            |b| b.size,
            || {
                profile(&self.gpu.caps, |pr| {
                    Buffer::new(
                        &self.gpu.ctx,
                        size.next_power_of_two()
                            .max(256 * 1024)
                            .next_multiple_of(self.gpu.caps.bitstream_size_alignment.max(1)),
                        vk::BufferUsageFlags::VIDEO_DECODE_SRC_KHR,
                        Some(pr),
                    )
                })
            },
        )?;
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
            .map(|(_, r)| vk::VideoDecodeH265DpbSlotInfoKHR::default().std_reference_info(r))
            .collect();
        let references: Vec<_> = p
            .references
            .iter()
            .zip(&resources)
            .zip(&mut infos)
            .map(|(((i, _), r), info)| {
                vk::VideoReferenceSlotInfoKHR::default()
                    .slot_index(*i as i32)
                    .picture_resource(r)
                    .push(info)
            })
            .collect();
        let mut bound = references.clone();
        bound.push(
            vk::VideoReferenceSlotInfoKHR::default()
                .slot_index(-1)
                .picture_resource(&dst),
        );
        let mut flags = vk::native::StdVideoDecodeH265ReferenceInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: vk::native::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        };
        flags.set_unused_for_reference(u32::from(p.header.flags.IsReference() == 0));
        let reference = vk::native::StdVideoDecodeH265ReferenceInfo {
            flags,
            PicOrderCntVal: p.header.PicOrderCntVal,
        };
        let mut dpb = vk::VideoDecodeH265DpbSlotInfoKHR::default().std_reference_info(&reference);
        let setup = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(p.slot as i32)
            .picture_resource(&dst)
            .push(&mut dpb);
        let mut codec = vk::VideoDecodeH265PictureInfoKHR::default()
            .std_picture_info(&p.header)
            .slice_segment_offsets(&p.offsets);
        let info = vk::VideoDecodeInfoKHR::default()
            .src_buffer(buffer.handle)
            .src_buffer_range(size)
            .dst_picture_resource(dst)
            .setup_reference_slot(&setup)
            .reference_slots(&references)
            .push(&mut codec);
        let (success, reused) = self.gpu.submit_reusing(&info, &bound, &image, buffer)?;
        if let Some(b) = reused {
            self.bitstream = Some(b);
        }
        let a = &self.params.sps;
        let color = a.vui.as_ref().map_or(
            ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            },
            |v| ColorInfo {
                matrix: v.data.matrix_coeffs,
                primaries: v.data.colour_primaries,
                transfer: v.data.transfer_characteristics,
                full_range: v.data.flags.video_full_range_flag() != 0,
            },
        );
        let depth = if self.gpu.caps.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            8
        } else {
            10
        };
        let metadata = rpv_core::VideoMetadata::h26x(
            color,
            depth,
            a.vui
                .as_ref()
                .is_some_and(|v| v.data.flags.colour_description_present_flag() != 0),
            a.vui
                .as_ref()
                .is_some_and(|v| v.data.flags.video_signal_type_present_flag() != 0),
            a.vui
                .as_ref()
                .filter(|v| v.data.flags.chroma_loc_info_present_flag() != 0)
                .map(|v| {
                    [
                        v.data.chroma_sample_loc_type_top_field,
                        v.data.chroma_sample_loc_type_bottom_field,
                    ]
                }),
            p.hdr,
        );
        let metadata = crate::compression::hevc(metadata, &self.params, p);
        self.gpu.slots[p.slot as usize] = Some(
            self.gpu
                .frame(
                    image,
                    p.pts,
                    a.width,
                    a.height,
                    color,
                    [a.crop[0] * 2, a.crop[2] * 2],
                )
                .with_metadata(metadata),
        );
        Ok(success)
    }
    pub fn reset(&mut self) {
        self.gpu.reset();
    }
}
