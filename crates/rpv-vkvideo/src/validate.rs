use rpv_core::{Error, Result};
use rpv_h264::{Params, Picture};

pub(crate) struct Limits {
    pub bytes: usize,
    pub slots: u32,
    pub refs: u32,
}
pub(crate) fn h264_picture(
    p: &Picture,
    limits: &Limits,
    live: &[bool],
    params: &Params,
) -> Result<()> {
    let invalid = || Error::Invalid("H.264 decode limits, slice offsets or live references".into());
    if p.slot as u32 >= limits.slots
        || p.slot as usize >= live.len()
        || p.bitstream.len() > limits.bytes
    {
        return Err(invalid());
    }
    if p.header.seq_parameter_set_id != params.sps.id
        || p.header.pic_parameter_set_id != params.pps.id
        || params.pps.sps_id != params.sps.id
    {
        return Err(invalid());
    }
    if p.missing {
        return if p.bitstream.is_empty() && p.offsets.is_empty() && p.references.is_empty() {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    if p.header.flags.is_intra() == 0 && p.references.is_empty() {
        return Err(invalid());
    }
    if p.bitstream.is_empty() || p.offsets.is_empty() || p.offsets.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(invalid());
    }
    for &offset in &p.offsets {
        if p.bitstream.get(offset as usize..offset as usize + 3) != Some(&[0, 0, 1][..])
            || offset as usize + 3 >= p.bitstream.len()
        {
            return Err(invalid());
        }
    }
    let mut count = 0;
    for (i, (slot, info)) in p.references.iter().enumerate() {
        if *slot as u32 >= limits.slots
            || !live.get(*slot as usize).copied().unwrap_or(false)
            || p.references[..i].iter().any(|r| r.0 == *slot)
        {
            return Err(invalid());
        }
        if *slot == p.slot {
            let opposite = if p.header.flags.bottom_field_flag() != 0 {
                info.flags.top_field_flag() != 0 && info.flags.bottom_field_flag() == 0
            } else {
                info.flags.bottom_field_flag() != 0 && info.flags.top_field_flag() == 0
            };
            if p.header.flags.field_pic_flag() == 0
                || p.header.flags.complementary_field_pair() == 0
                || !opposite
            {
                return Err(invalid());
            }
        }
        count += if info.flags.top_field_flag() != 0 && info.flags.bottom_field_flag() != 0 {
            2
        } else {
            1
        };
    }
    if count > limits.refs {
        return Err(invalid());
    }
    Ok(())
}
pub(crate) fn h264_params(p: &Params) -> Result<()> {
    if p.pps.groups > 1 {
        return Err(Error::Unsupported("H.264 FMO slice groups".into()));
    }
    if p.sps.chroma != 1 || p.sps.separate_plane || p.sps.depth_luma != 8 || p.sps.depth_chroma != 8
    {
        return Err(Error::Unsupported(
            "H.264 hardware supports only 8-bit 4:2:0".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::native as s;
    use std::sync::Arc;
    fn picture() -> Picture {
        let mut flags = s::StdVideoDecodeH264PictureInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: s::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        };
        flags.set_is_intra(1);
        Picture {
            header: s::StdVideoDecodeH264PictureInfo {
                flags,
                seq_parameter_set_id: 0,
                pic_parameter_set_id: 0,
                reserved1: 0,
                reserved2: 0,
                frame_num: 0,
                idr_pic_id: 0,
                PicOrderCnt: [0; 2],
            },
            bitstream: vec![0, 0, 1, 0x65, 0x88],
            offsets: vec![0],
            slot: 1,
            references: Vec::new(),
            pts: 0,
            missing: false,
        }
    }
    #[test]
    fn invalid_sizes_slots_offsets_and_missing_references_cannot_reach_decode() {
        let limits = Limits {
            bytes: 256,
            slots: 17,
            refs: 16,
        };
        let live = [false; 17];
        assert!(h264_picture(&picture(), &limits, &live, &params()).is_ok());
        let mut p = picture();
        p.bitstream.resize(257, 0);
        assert!(matches!(
            h264_picture(&p, &limits, &live, &params()),
            Err(Error::Invalid(_))
        ));
        p = picture();
        p.slot = 17;
        assert!(h264_picture(&p, &limits, &live, &params()).is_err());
        p = picture();
        p.offsets = vec![5];
        assert!(h264_picture(&p, &limits, &live, &params()).is_err());
        p = picture();
        p.offsets = vec![0, 0];
        assert!(h264_picture(&p, &limits, &live, &params()).is_err());
        p = picture();
        p.references.push((
            0,
            s::StdVideoDecodeH264ReferenceInfo {
                flags: s::StdVideoDecodeH264ReferenceInfoFlags {
                    _bitfield_align_1: [],
                    _bitfield_1: s::__BindgenBitfieldUnit::new([0; 1]),
                    __bindgen_padding_0: [0; 3],
                },
                FrameNum: 0,
                reserved: 0,
                PicOrderCnt: [0; 2],
            },
        ));
        assert!(h264_picture(&p, &limits, &live, &params()).is_err());
        let mut live = [false; 17];
        live[0] = true;
        assert!(h264_picture(&p, &limits, &live, &params()).is_ok());
        p.references.push(p.references[0]);
        assert!(h264_picture(&p, &limits, &live, &params()).is_err());
    }
    fn params() -> Params {
        let sps = rpv_h264::syntax::parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        let pps = rpv_h264::syntax::parse_pps(&[0x68, 0xce, 0x0f, 0xc8], &sps).unwrap();
        Params {
            sps: Arc::new(sps),
            pps: Arc::new(pps),
        }
    }
    #[test]
    fn fmo_and_unsupported_formats_return_unsupported_before_session_creation() {
        let mut p = params();
        assert!(h264_params(&p).is_ok());
        Arc::make_mut(&mut p.pps).groups = 2;
        assert!(matches!(h264_params(&p), Err(Error::Unsupported(_))));
        Arc::make_mut(&mut p.pps).groups = 1;
        Arc::make_mut(&mut p.sps).depth_luma = 10;
        assert!(matches!(h264_params(&p), Err(Error::Unsupported(_))));
    }
    fn reference() -> s::StdVideoDecodeH264ReferenceInfo {
        s::StdVideoDecodeH264ReferenceInfo {
            flags: s::StdVideoDecodeH264ReferenceInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: s::__BindgenBitfieldUnit::new([0; 1]),
                __bindgen_padding_0: [0; 3],
            },
            FrameNum: 0,
            reserved: 0,
            PicOrderCnt: [0; 2],
        }
    }
    #[test]
    fn header_ids_must_match_bound_session_parameters() {
        let limits = Limits {
            bytes: 256,
            slots: 17,
            refs: 16,
        };
        let live = [false; 17];
        let mut p = picture();
        p.header.pic_parameter_set_id = 1;
        assert!(matches!(
            h264_picture(&p, &limits, &live, &params()),
            Err(Error::Invalid(_))
        ));
        p.header.pic_parameter_set_id = 0;
        p.header.seq_parameter_set_id = 1;
        assert!(matches!(
            h264_picture(&p, &limits, &live, &params()),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn predictive_picture_without_reference_is_rejected_after_seek() {
        let limits = Limits {
            bytes: 256,
            slots: 17,
            refs: 16,
        };
        let mut p = picture();
        p.header.flags.set_is_intra(0);
        assert!(matches!(
            h264_picture(&p, &limits, &[false; 17], &params()),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn frame_destination_cannot_overwrite_an_active_reference() {
        let limits = Limits {
            bytes: 256,
            slots: 17,
            refs: 16,
        };
        let mut p = picture();
        p.references.push((p.slot, reference()));
        assert!(matches!(
            h264_picture(&p, &limits, &[true; 17], &params()),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn complementary_field_can_read_only_the_opposite_field_in_its_slot() {
        let limits = Limits {
            bytes: 256,
            slots: 17,
            refs: 16,
        };
        let mut p = picture();
        p.header.flags.set_field_pic_flag(1);
        p.header.flags.set_complementary_field_pair(1);
        p.header.flags.set_bottom_field_flag(1);
        let mut r = reference();
        r.flags.set_top_field_flag(1);
        p.references.push((p.slot, r));
        assert!(h264_picture(&p, &limits, &[true; 17], &params()).is_ok());
        p.references[0].1.flags.set_bottom_field_flag(1);
        assert!(h264_picture(&p, &limits, &[true; 17], &params()).is_err());
    }
}

pub(crate) fn level(level: u32, maximum: Option<u32>) -> Result<()> {
    if maximum.is_none_or(|limit| level > limit) {
        return Err(rpv_core::Error::Unsupported(
            "video level exceeds device capabilities".into(),
        ));
    }
    Ok(())
}
#[cfg(test)]
mod level_tests {
    #[test]
    fn declared_levels_above_the_device_limit_or_unknown_limits_use_software() {
        assert!(super::level(6, Some(6)).is_ok());
        assert!(matches!(
            super::level(7, Some(6)),
            Err(rpv_core::Error::Unsupported(_))
        ));
        assert!(matches!(
            super::level(0, None),
            Err(rpv_core::Error::Unsupported(_))
        ));
        assert!(matches!(
            super::level(u32::MAX, Some(12)),
            Err(rpv_core::Error::Unsupported(_))
        ));
    }
}
