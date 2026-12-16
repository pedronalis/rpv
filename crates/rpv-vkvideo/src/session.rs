//! Owned H.264 video session. Submission lifetimes end only after timeline completion.
use crate::{
    CodecCaps, DeviceContext,
    validate::{self, Limits},
    vk_error,
};
use ash::{vk, vk::TaggedStructure};
use rpv_core::{ColorInfo, Error, Result};
use rpv_h264::{Params, Picture};
use std::sync::Arc;
pub(crate) const MAX_BITSTREAM: usize = 64 * 1024 * 1024;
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
    validate::level(p.with_std(|sps, _| sps.level_idc), c.max_level)?;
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
    gpu: crate::video_session::VideoSession,
    pub params: Params,
}
impl std::ops::Deref for Session {
    type Target = crate::video_session::VideoSession;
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
    let sps_dpb = p
        .sps
        .vui
        .as_ref()
        .map_or(p.sps.max_refs, |v| v.max_dpb.max(p.sps.max_refs)) as u32;
    crate::video_session::dpb_pool_layers(rpv_core::Codec::H264, Some(sps_dpb))
}
impl Session {
    pub fn new(ctx: &Arc<DeviceContext>, params: Params) -> Result<Self> {
        let caps = capabilities(ctx, &params)?;
        let gpu = crate::video_session::VideoSession::new(
            ctx,
            caps,
            extent(&params),
            pool_layers(&params),
        )?;
        let mut s = Self { gpu, params };
        s.set_params(s.params.clone())?;
        Ok(s)
    }
    pub fn set_params(&mut self, params: Params) -> Result<()> {
        let caps = capabilities(&self.ctx, &params)?;
        if extent(&params) != extent(&self.params)
            || caps.profile != self.caps.profile
            || pool_layers(&params) > self.pool_layers()
        {
            if self.slots.iter().any(Option::is_some) {
                return Err(Error::Invalid(
                    "H.264 coded format changed with live DPB slots".into(),
                ));
            }
            let replacement = Self::new(&self.ctx, params)?;
            *self = replacement;
            return Ok(());
        }
        self.gpu.wait()?;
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
    pub fn picture(&mut self, p: &Picture, validated: bool) -> Result<bool> {
        const MAX_REFS: usize = 16;
        if !validated {
            let mut live = [false; 64];
            let live_len = self.slots.len().min(live.len());
            for (dst, src) in live[..live_len].iter_mut().zip(&self.slots) {
                *dst = src.is_some();
            }
            validate::h264_picture(
                p,
                &Limits {
                    bytes: MAX_BITSTREAM,
                    slots: self.caps.max_dpb_slots,
                    refs: self.caps.max_active_refs,
                },
                &live[..live_len],
                &self.params,
            )?;
        }
        if p.missing {
            let original = self.params.clone();
            let mut temporary = original.clone();
            Arc::make_mut(&mut temporary.pps).entropy = false;
            let generated = crate::missing::materialize(&temporary, p)?;
            if original.pps.entropy {
                self.set_params(temporary)?;
            }
            let result = self.picture(&generated, false);
            if original.pps.entropy {
                self.set_params(original)?;
            }
            return result;
        }
        let n = p.references.len();
        if n > MAX_REFS {
            return Err(Error::Invalid(
                "H.264 reference count exceeds session limit".into(),
            ));
        }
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
        let (buffer, size) = self.gpu.prepare_bitstream(&p.bitstream)?;
        let mut resources = [vk::VideoPictureResourceInfoKHR::default(); MAX_REFS];
        let mut infos = [vk::VideoDecodeH264DpbSlotInfoKHR::default(); MAX_REFS];
        for (idx, (i, r)) in p.references.iter().enumerate() {
            let frame = self
                .slots
                .get(*i as usize)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Invalid("inactive H.264 reference slot".into()))?;
            resources[idx] = frame.lease.image.resource();
            infos[idx] = vk::VideoDecodeH264DpbSlotInfoKHR::default().std_reference_info(r);
        }
        let mut references = [vk::VideoReferenceSlotInfoKHR::default(); MAX_REFS];
        let mut bound = [vk::VideoReferenceSlotInfoKHR::default(); MAX_REFS + 1];
        for (idx, (((i, _), res), info)) in p
            .references
            .iter()
            .zip(&resources[..n])
            .zip(&mut infos[..n])
            .enumerate()
        {
            let slot_ref = vk::VideoReferenceSlotInfoKHR::default()
                .slot_index(*i as i32)
                .picture_resource(res)
                .push(info);
            references[idx] = slot_ref;
            bound[idx] = slot_ref;
        }
        let mut bound_len = n;
        if !resources[..n]
            .iter()
            .any(|r| r.image_view_binding == dst.image_view_binding)
        {
            bound[bound_len] = vk::VideoReferenceSlotInfoKHR::default()
                .slot_index(-1)
                .picture_resource(&dst);
            bound_len += 1;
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
            .reference_slots(&references[..n])
            .push(&mut h264);
        let successful = self
            .gpu
            .submit(&info, &bound[..bound_len], &image, buffer)?;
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
        let depth = if self.gpu.caps.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            8
        } else {
            10
        };
        let metadata = rpv_core::VideoMetadata::h26x(
            color,
            depth,
            a.vui.as_ref().is_some_and(|v| v.colour_description),
            a.vui.as_ref().is_some_and(|v| v.video_signal),
            a.vui.as_ref().and_then(|v| v.chroma_loc),
            p.hdr,
        );
        let metadata = crate::compression::h264(metadata, &self.params, p);
        self.gpu.slots[p.slot as usize] = Some(
            self.gpu
                .frame(
                    image,
                    p.pts,
                    a.width,
                    a.height,
                    color,
                    [a.crop[0] * 2, a.crop[2] * if a.frame_only { 2 } else { 4 }],
                )
                .with_metadata(metadata),
        );
        Ok(successful)
    }
    pub fn reset(&mut self) {
        self.gpu.reset();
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
