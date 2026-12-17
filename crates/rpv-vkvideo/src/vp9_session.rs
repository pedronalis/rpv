//! VP9 native picture chains; one coincident DPB survives resolution changes.
use crate::{
    CodecCaps, DeviceContext, session::MAX_BITSTREAM, validate::Limits,
    video_session::VideoSession, vp9_validate,
};
use ash::{vk, vk::TaggedStructure};
use rpv_core::{Codec, ColorInfo, Error, Result};
use rpv_vp9::{Params, Picture};
use std::sync::Arc;
pub(crate) fn capabilities(ctx: &DeviceContext, p: &Params) -> Result<CodecCaps> {
    vp9_validate::parameters(p)?;
    if !ctx.requirements.unified_layouts {
        return Err(Error::Unsupported(
            "shared VP9 images require unifiedImageLayoutsVideo".into(),
        ));
    }
    let c = ctx
        .requirements
        .codecs
        .iter()
        .find(|c| {
            c.codec == Codec::Vp9
                && c.profile == p.profile as u32
                && c.bit_depth == p.depth
                && c.coincide
        })
        .cloned()
        .ok_or_else(|| Error::Unsupported("VP9 profile or bit depth unavailable".into()))?;
    if p.width < c.min_extent.width
        || p.height < c.min_extent.height
        || p.width > c.max_extent.width
        || p.height > c.max_extent.height
        || c.max_dpb_slots < 9
        || c.max_active_refs < 3
    {
        return Err(Error::Unsupported(
            "VP9 extent or DPB exceeds capabilities".into(),
        ));
    }
    Ok(c)
}
pub(crate) struct Session {
    gpu: VideoSession,
    pub params: Params,
    pub reserved: vk::Extent2D,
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
        let reserved = reservation(caps.max_extent, params.width, params.height);
        let gpu = VideoSession::new(
            ctx,
            caps,
            reserved,
            crate::video_session::dpb_pool_layers(Codec::Vp9, None),
        )?;
        Ok(Self {
            gpu,
            params,
            reserved,
        })
    }
    pub fn set_params(&mut self, params: Params) -> Result<()> {
        let caps = capabilities(&self.ctx, &params)?;
        if caps.profile != self.caps.profile
            || caps.bit_depth != self.caps.bit_depth
            || within_reservation(self.reserved, params.width, params.height).is_err()
        {
            if self.slots.iter().any(Option::is_some) {
                return Err(Error::Invalid(
                    "VP9 format changed with live reference slots".into(),
                ));
            }
            *self = Self::new(&self.ctx, params)?;
        } else {
            within_reservation(self.reserved, params.width, params.height)?;
            self.params = params;
        }
        Ok(())
    }
    pub fn picture(&mut self, p: &Picture, validated: bool) -> Result<bool> {
        const MAX_REFS: usize = 4;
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
                p.references.iter().copied(),
                &dimensions[..live_len],
            )?;
            vp9_validate::picture(
                p,
                &Limits {
                    bytes: MAX_BITSTREAM,
                    slots: self.caps.max_dpb_slots,
                    refs: self.caps.max_active_refs,
                },
                &live[..live_len],
                &self.params,
            )?;
            within_reservation(self.reserved, p.header.width, p.header.height)?;
        }
        let n = p.references.len();
        if n > MAX_REFS {
            return Err(Error::Invalid(
                "VP9 reference count exceeds session limit".into(),
            ));
        }
        let image = self.gpu.acquire()?;
        let dst = image.resource().coded_extent(vk::Extent2D {
            width: p.header.width,
            height: p.header.height,
        });
        let (buffer, size) = self.gpu.prepare_bitstream(&p.bitstream)?;
        let mut resources = [vk::VideoPictureResourceInfoKHR::default(); MAX_REFS];
        for (idx, i) in p.references.iter().enumerate() {
            let f = self
                .slots
                .get(*i as usize)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Invalid("inactive VP9 reference slot".into()))?;
            resources[idx] = f.lease.image.resource().coded_extent(vk::Extent2D {
                width: f.width,
                height: f.height,
            });
        }
        let mut references = [vk::VideoReferenceSlotInfoKHR::default(); MAX_REFS];
        let mut bound = [vk::VideoReferenceSlotInfoKHR::default(); MAX_REFS + 1];
        for (idx, (i, res)) in p.references.iter().zip(&resources[..n]).enumerate() {
            let slot_ref = vk::VideoReferenceSlotInfoKHR::default()
                .slot_index(*i as i32)
                .picture_resource(res);
            references[idx] = slot_ref;
            bound[idx] = slot_ref;
        }
        bound[n] = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(-1)
            .picture_resource(&dst);
        let setup = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(p.slot as i32)
            .picture_resource(&dst);
        let success = p.header.with_std(|header| {
            let mut codec = vk::VideoDecodeVP9PictureInfoKHR::default()
                .std_picture_info(header)
                .reference_name_slot_indices(p.reference_slots)
                .uncompressed_header_offset(0)
                .compressed_header_offset(p.compressed_header_offset)
                .tiles_offset(p.tiles_offset);
            self.gpu.submit(
                &vk::VideoDecodeInfoKHR::default()
                    .src_buffer(buffer.handle)
                    .src_buffer_range(size)
                    .dst_picture_resource(dst)
                    .setup_reference_slot(&setup)
                    .reference_slots(&references[..n])
                    .push(&mut codec),
                &bound[..=n],
                &image,
                buffer,
            )
        })?;
        let (color, metadata) = vp9_color_metadata(&p.header.color);
        let metadata = crate::compression::vp9(metadata, p);
        self.gpu.slots[p.slot as usize] = Some(
            self.gpu
                .frame(image, p.pts, p.header.width, p.header.height, color, [0; 2])
                .with_metadata(metadata),
        );
        Ok(success)
    }
    pub fn reset(&mut self) {
        self.gpu.reset();
    }
}

// VP9 has no sequence maximum; retain entropy contexts and references across resizing.
// Allocate only the physical extent needed by this picture.
pub(crate) fn reservation(max: vk::Extent2D, width: u32, height: u32) -> vk::Extent2D {
    vk::Extent2D {
        width: (width + (width & 1)).min(max.width),
        height: (height + (height & 1)).min(max.height),
    }
}
pub(crate) fn within_reservation(reserved: vk::Extent2D, width: u32, height: u32) -> Result<()> {
    if width > reserved.width || height > reserved.height {
        return Err(Error::Invalid(
            "VP9 resolution exceeds the session's reserved extent".into(),
        ));
    }
    Ok(())
}
fn vp9_color_metadata(
    c: &vk::native::StdVideoVP9ColorConfig,
) -> (ColorInfo, rpv_core::VideoMetadata) {
    let (matrix, primaries, transfer) = match c.color_space {
        1 | 3 => (6, 6, 6),
        2 => (1, 1, 1),
        4 => (7, 7, 7),
        5 => (9, 9, 2),
        7 => (0, 1, 13),
        _ => (2, 2, 2),
    };
    let color = ColorInfo {
        matrix,
        primaries,
        transfer,
        full_range: c.color_space == 7 || c.flags.color_range() != 0,
    };
    let mut metadata = rpv_core::VideoMetadata::decoded(color, c.BitDepth);
    metadata.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
    metadata.decoded.presence.matrix = matrix != 2;
    metadata.decoded.presence.primaries = primaries != 2;
    metadata.decoded.presence.transfer = transfer != 2;
    metadata.decoded.presence.range = color.full_range;
    (color, metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vp9_bt2020_leaves_transfer_for_container_and_unknown_leaves_range_unspecified() {
        let mut c = rpv_vp9::data::color();
        c.BitDepth = 10;
        c.color_space = 5;
        let (color, mut m) = vp9_color_metadata(&c);
        assert_eq!((color.matrix, color.primaries, color.transfer), (9, 9, 2));
        assert!(!m.decoded.presence.transfer);
        assert!(!m.decoded.presence.range);
        let mut container = rpv_core::video_metadata::FrameMetadata::unspecified(10);
        container.color.origin = rpv_core::video_metadata::Origin::Container;
        container.color.value.transfer = 16;
        container.presence.transfer = true;
        container.color.value.range = rpv_core::video_metadata::Range::Full;
        container.presence.range = true;
        m.container = Some(container);
        let resolved = m.resolve_for(10, 2160).metadata.color.value;
        assert_eq!(
            (resolved.matrix, resolved.primaries, resolved.transfer),
            (9, 9, 16)
        );
        assert_eq!(resolved.range, rpv_core::video_metadata::Range::Full);

        let mut unk = rpv_vp9::data::color();
        unk.BitDepth = 8;
        unk.color_space = 0;
        let (uc, um) = vp9_color_metadata(&unk);
        assert_eq!((uc.matrix, uc.primaries, uc.transfer), (2, 2, 2));
        assert!(!um.decoded.presence.matrix && !um.decoded.presence.range);
        let sd = um.resolve_for(8, 480).metadata.color.value;
        assert_eq!((sd.matrix, sd.primaries, sd.transfer), (6, 6, 6));
    }
    #[test]
    fn reservation_uses_the_actual_padded_picture_and_damage_is_not_unsupported() {
        let max = vk::Extent2D {
            width: 8192,
            height: 8192,
        };
        assert_eq!(
            reservation(max, 320, 180),
            vk::Extent2D {
                width: 320,
                height: 180
            }
        );
        assert_eq!(
            reservation(max, 4097, 2401),
            vk::Extent2D {
                width: 4098,
                height: 2402
            }
        );
        assert!(matches!(
            within_reservation(reservation(max, 320, 180), 3840, 2160),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn session_envelope_accepts_4k_resize_and_rejects_overflow() {
        let r = reservation(
            vk::Extent2D {
                width: 8192,
                height: 8192,
            },
            320,
            180,
        );
        assert!(within_reservation(r, 320, 180).is_ok());
        assert!(within_reservation(r, 4097, 2160).is_err());
        assert!(within_reservation(r, 3840, 2305).is_err());
        let r = reservation(
            vk::Extent2D {
                width: 8192,
                height: 8192,
            },
            7680,
            4320,
        );
        assert!(within_reservation(r, 7680, 4320).is_ok());
    }
}
