//! AV1 native chains; the reconstructed DPB always remains free of film grain.
use crate::{
    CodecCaps, DeviceContext, av1_validate, session::MAX_BITSTREAM, validate::Limits,
    video_session::VideoSession, vk_error,
};
use ash::{vk, vk::TaggedStructure};
use rpv_av1::{Params, Picture};
use rpv_core::{Codec, ColorInfo, Error, Result};
use std::sync::Arc;
pub(crate) fn extent(p: &Params) -> vk::Extent2D {
    vk::Extent2D {
        width: p.width,
        height: p.height,
    }
}
pub(crate) fn capabilities(ctx: &DeviceContext, p: &Params) -> Result<CodecCaps> {
    av1_validate::parameters(p)?;
    if !ctx.requirements.unified_layouts {
        return Err(Error::Unsupported(
            "shared AV1 images require unifiedImageLayoutsVideo".into(),
        ));
    }
    let c = ctx
        .requirements
        .codecs
        .iter()
        .find(|c| {
            c.codec == Codec::Av1
                && c.profile == p.profile as u32
                && c.bit_depth == p.depth
                && c.coincide
        })
        .cloned()
        .ok_or_else(|| Error::Unsupported("AV1 profile or depth unavailable".into()))?;
    if p.ops[0].level != 31 {
        crate::validate::level(p.ops[0].level as u32, c.max_level)?;
    }
    if p.width < c.min_extent.width
        || p.height < c.min_extent.height
        || p.width > c.max_extent.width
        || p.height > c.max_extent.height
        || c.max_dpb_slots < 9
        || c.max_active_refs < 7
    {
        return Err(Error::Unsupported(
            "AV1 extent or DPB exceeds capabilities".into(),
        ));
    }
    Ok(c)
}
pub(crate) fn frame_extent(c: &CodecCaps, h: &rpv_av1::header::Header) -> Result<()> {
    if h.upscaled < c.min_extent.width
        || h.height < c.min_extent.height
        || h.upscaled > c.max_extent.width
        || h.height > c.max_extent.height
    {
        return Err(Error::Unsupported(
            "AV1 frame extent exceeds device capabilities".into(),
        ));
    }
    Ok(())
}
pub(crate) struct Session {
    gpu: VideoSession,
    pub params: Params,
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
impl Session {
    pub fn new(ctx: &Arc<DeviceContext>, params: Params) -> Result<Self> {
        let caps = capabilities(ctx, &params)?;
        let gpu = VideoSession::new(
            ctx,
            caps,
            extent(&params),
            crate::video_session::dpb_pool_layers(Codec::Av1, None),
        )?;
        let mut s = Self { gpu, params };
        s.set_params(s.params.clone())?;
        Ok(s)
    }
    pub fn set_params(&mut self, params: Params) -> Result<()> {
        av1_validate::sequence_change(
            &self.params,
            &params,
            self.slots.iter().any(Option::is_some),
        )?;
        let caps = capabilities(&self.ctx, &params)?;
        if !Arc::ptr_eq(&params, &self.params)
            || extent(&params) != extent(&self.params)
            || caps.profile != self.caps.profile
            || caps.bit_depth != self.caps.bit_depth
        {
            if self.slots.iter().any(Option::is_some) {
                return Err(Error::Invalid(
                    "AV1 sequence changed with live DPB slots".into(),
                ));
            }
            *self = Self::new(&self.ctx, params)?;
            return Ok(());
        }
        self.gpu.wait()?;
        let handle = params
            .with_std(|seq| {
                let mut seq = *seq;
                seq.flags.set_film_grain_params_present(0);
                let mut codec = vk::VideoDecodeAV1SessionParametersCreateInfoKHR::default()
                    .std_sequence_header(&seq);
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
        const MAX_REFS: usize = 8;
        if !validated {
            let mut dimensions = [None; 64];
            let mut live = [false; 64];
            let live_len = self.slots.len().min(live.len());
            for i in 0..live_len {
                if let Some(f) = &self.slots[i] {
                    dimensions[i] = Some((f.width, f.height));
                    live[i] = true;
                }
            }
            crate::validate::reference_sizes(
                p.header.width,
                p.header.height,
                p.references.iter().map(|(slot, _)| *slot),
                &dimensions[..live_len],
            )?;
            av1_validate::picture(
                p,
                &Limits {
                    bytes: MAX_BITSTREAM,
                    slots: self.caps.max_dpb_slots,
                    refs: self.caps.max_active_refs,
                },
                &live[..live_len],
                &self.params,
            )?;
            frame_extent(&self.caps, &p.header)?;
            if p.header.data.flags.apply_grain() != 0 {
                crate::grain::validate(
                    &self.ctx,
                    p.header.upscaled,
                    p.header.height,
                    self.caps.bit_depth,
                    &p.header.grain,
                )?;
            }
        }
        let n = p.references.len();
        if n > MAX_REFS {
            return Err(Error::Invalid(
                "AV1 reference count exceeds session limit".into(),
            ));
        }
        let image = self.gpu.acquire()?;
        let dst = image.resource().coded_extent(vk::Extent2D {
            width: p.header.upscaled,
            height: p.header.height,
        });
        let (buffer, size) = self.gpu.prepare_bitstream(&p.bitstream)?;
        let mut resources = [vk::VideoPictureResourceInfoKHR::default(); MAX_REFS];
        let mut infos = [vk::VideoDecodeAV1DpbSlotInfoKHR::default(); MAX_REFS];
        for (idx, (i, r)) in p.references.iter().enumerate() {
            let f = self
                .slots
                .get(*i as usize)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Invalid("inactive AV1 reference slot".into()))?;
            resources[idx] = f.lease.image.resource().coded_extent(vk::Extent2D {
                width: f.width,
                height: f.height,
            });
            infos[idx] = vk::VideoDecodeAV1DpbSlotInfoKHR::default().std_reference_info(r);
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
        bound[n] = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(-1)
            .picture_resource(&dst);
        let reference = reference_info(&p.header, self.params.order_bits);
        let mut dpb = vk::VideoDecodeAV1DpbSlotInfoKHR::default().std_reference_info(&reference);
        let setup = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(p.slot as i32)
            .picture_resource(&dst)
            .push(&mut dpb);
        let success = with_header(&p.header, |header| {
            let mut codec = vk::VideoDecodeAV1PictureInfoKHR::default()
                .std_picture_info(header)
                .reference_name_slot_indices(p.reference_slots)
                .frame_header_offset(p.frame_header_offset)
                .tile_offsets(&p.offsets)
                .tile_sizes(&p.sizes);
            let info = vk::VideoDecodeInfoKHR::default()
                .src_buffer(buffer.handle)
                .src_buffer_range(size)
                .dst_picture_resource(dst)
                .setup_reference_slot(&setup)
                .reference_slots(&references[..n])
                .push(&mut codec);
            self.gpu.submit(&info, &bound[..=n], &image, buffer)
        })?;
        let depth = if self.gpu.caps.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            8
        } else {
            10
        };
        let (color, metadata) = av1_color_metadata(&self.params.color, depth, p.hdr);
        let metadata = crate::compression::av1(metadata, &self.params, p);
        self.gpu.slots[p.slot as usize] = Some(
            self.gpu
                .frame(
                    image,
                    p.pts,
                    p.header.upscaled,
                    p.header.height,
                    color,
                    [0; 2],
                )
                .with_metadata(metadata),
        );
        Ok(success)
    }
    pub fn reset(&mut self) {
        self.gpu.reset();
    }
}
pub(crate) fn reference_info(
    h: &rpv_av1::header::Header,
    bits: u8,
) -> vk::native::StdVideoDecodeAV1ReferenceInfo {
    let mut flags = vk::native::StdVideoDecodeAV1ReferenceInfoFlags {
        _bitfield_align_1: [],
        _bitfield_1: vk::native::__BindgenBitfieldUnit::new([0; 4]),
    };
    flags.set_disable_frame_end_update_cdf(h.data.flags.disable_frame_end_update_cdf());
    flags.set_segmentation_enabled(h.data.flags.segmentation_enabled());
    let mut bias = 0;
    if bits > 0 {
        let m = 1i32 << (bits - 1);
        for i in 1..8 {
            let d = h.data.OrderHints[i] as i32 - h.data.OrderHint as i32;
            if ((d & (m - 1)) - (d & m)) > 0 {
                bias |= 1 << i;
            }
        }
    }
    vk::native::StdVideoDecodeAV1ReferenceInfo {
        flags,
        frame_type: h.data.frame_type as u8,
        RefFrameSignBias: bias,
        OrderHint: h.data.OrderHint,
        SavedOrderHints: h.data.OrderHints,
    }
}

fn with_header<T>(
    h: &rpv_av1::header::Header,
    f: impl FnOnce(&vk::native::StdVideoDecodeAV1PictureInfo) -> T,
) -> T {
    h.with_std(|header| {
        let mut header = *header;
        header.flags.set_apply_grain(0);
        header.pFilmGrain = std::ptr::null();
        let mut cdef = h.cdef;
        for v in cdef
            .cdef_y_sec_strength
            .iter_mut()
            .chain(&mut cdef.cdef_uv_sec_strength)
        {
            if *v == 4 {
                *v = 3;
            }
        }
        let mut restoration = h.restoration;
        for v in &mut restoration.LoopRestorationSize {
            if *v != 0 {
                *v = (*v).ilog2() as u16 - 5;
            }
        }
        header.pCDEF = &cdef;
        header.pLoopRestoration = &restoration;
        f(&header)
    })
}
fn av1_color_metadata(
    c: &vk::native::StdVideoAV1ColorConfig,
    depth: u8,
    hdr: rpv_core::hdr::HdrState,
) -> (ColorInfo, rpv_core::VideoMetadata) {
    let described = c.flags.color_description_present_flag() != 0;
    let (matrix, primaries, transfer) = if described {
        (
            c.matrix_coefficients as u8,
            c.color_primaries as u8,
            c.transfer_characteristics as u8,
        )
    } else {
        (2, 2, 2)
    };
    let color = ColorInfo {
        matrix,
        primaries,
        transfer,
        full_range: c.flags.color_range() != 0,
    };
    let mut metadata = rpv_core::VideoMetadata::decoded(color, depth);
    metadata.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
    metadata.decoded.presence.matrix = described && matrix != 2;
    metadata.decoded.presence.primaries = described && primaries != 2;
    metadata.decoded.presence.transfer = described && transfer != 2;
    metadata.decoded.presence.range = described || color.full_range;
    hdr.apply_to(
        &mut metadata.decoded,
        rpv_core::video_metadata::Origin::Bitstream,
    );
    metadata.decoded.color.value.chroma_location = match c.chroma_sample_position {
        1 => Some(rpv_core::video_metadata::ChromaLocation::Left),
        2 => Some(rpv_core::video_metadata::ChromaLocation::TopLeft),
        3 => Some(rpv_core::video_metadata::ChromaLocation::Unknown(3)),
        _ => None,
    };
    metadata.decoded.presence.chroma_location =
        metadata.decoded.color.value.chroma_location.is_some();
    (color, metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn av1_without_color_description_flag_yields_unspecified_presence() {
        let mut c = rpv_av1::data::color();
        c.color_primaries = 1;
        c.transfer_characteristics = 1;
        c.matrix_coefficients = 1;
        c.flags.set_color_description_present_flag(0);
        c.flags.set_color_range(0);
        let (color, mut m) = av1_color_metadata(&c, 8, Default::default());
        assert_eq!((color.matrix, color.primaries, color.transfer), (2, 2, 2));
        assert!(!m.decoded.presence.matrix);
        assert!(!m.decoded.presence.primaries);
        assert!(!m.decoded.presence.transfer);
        assert!(!m.decoded.presence.range);
        let mut container = rpv_core::video_metadata::FrameMetadata::unspecified(8);
        container.color.origin = rpv_core::video_metadata::Origin::Container;
        container.color.value.matrix = 6;
        container.presence.matrix = true;
        container.color.value.range = rpv_core::video_metadata::Range::Full;
        container.presence.range = true;
        m.container = Some(container);
        let r = m.resolve_for(8, 1080).metadata.color.value;
        assert_eq!(r.matrix, 6);
        assert_eq!(r.range, rpv_core::video_metadata::Range::Full);
    }
    #[test]
    fn native_header_disables_grain_and_encodes_cdef_and_restoration_for_stdvideo() {
        let mut h = rpv_av1::header::Header::default();
        h.data.flags.set_apply_grain(1);
        h.cdef.cdef_y_sec_strength[0] = 4;
        h.cdef.cdef_uv_sec_strength[0] = 2;
        h.restoration.LoopRestorationSize = [64, 128, 256];
        with_header(&h, |native| {
            assert_eq!(native.flags.apply_grain(), 0);
            assert!(native.pFilmGrain.is_null());
            let c = unsafe { &*native.pCDEF };
            let r = unsafe { &*native.pLoopRestoration };
            assert_eq!(
                (c.cdef_y_sec_strength[0], c.cdef_uv_sec_strength[0]),
                (3, 2)
            );
            assert_eq!(r.LoopRestorationSize, [1, 2, 3]);
        });
        assert_eq!(h.data.flags.apply_grain(), 1);
        assert_eq!(h.restoration.LoopRestorationSize, [64, 128, 256]);
    }
}
