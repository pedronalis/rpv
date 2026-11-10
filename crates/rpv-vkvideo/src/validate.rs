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
    let complementary =
        p.header.flags.field_pic_flag() != 0 && p.header.flags.complementary_field_pair() != 0;
    if live.get(p.slot as usize).copied().unwrap_or(false) != complementary {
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
    if p.recovery
        .is_some_and(|point| point.frame_count >= (1u32 << params.sps.log2_frame_num))
    {
        return Err(invalid());
    }
    if p.header.flags.is_intra() == 0 {
        for (i, &offset) in p.offsets.iter().enumerate() {
            let end = p
                .offsets
                .get(i + 1)
                .map_or(p.bitstream.len(), |&v| v as usize);
            let nal = p
                .bitstream
                .get(offset as usize + 3..end)
                .ok_or_else(invalid)?;
            let slice = rpv_h264::syntax::parse_slice(nal, &params.sps, &params.pps)?;
            h264_lists_complete(&slice, params, &p.references)?;
        }
    }
    Ok(())
}
fn h264_lists_complete(
    slice: &rpv_h264::syntax::Slice,
    params: &Params,
    refs: &[(u8, ash::vk::native::StdVideoDecodeH264ReferenceInfo)],
) -> Result<()> {
    if matches!(slice.kind, 2 | 4) {
        return Ok(());
    }
    let invalid = || Error::Invalid("H.264 incomplete active reference list".into());
    let max_frame = 1u32 << params.sps.log2_frame_num;
    let max_num = max_frame * (if slice.field { 2 } else { 1 });
    let current =
        u32::from(slice.frame_num) * (if slice.field { 2 } else { 1 }) + u32::from(slice.field);
    let mut available = Vec::new();
    for (_, r) in refs {
        let long = r.flags.used_for_long_term_reference() != 0;
        let value = if !long && r.FrameNum > slice.frame_num {
            i64::from(r.FrameNum) - i64::from(max_frame)
        } else {
            i64::from(r.FrameNum)
        };
        if slice.field {
            let top = r.flags.top_field_flag() != 0;
            let bottom = r.flags.bottom_field_flag() != 0;
            if top || !bottom {
                available.push((long, value * 2 + i64::from(!slice.bottom)));
            }
            if bottom || !top {
                available.push((long, value * 2 + i64::from(slice.bottom)));
            }
        } else {
            available.push((long, value));
        }
    }
    for i in 0..if slice.kind == 1 { 2 } else { 1 } {
        let mut list = available.clone();
        let mut predicted = current;
        for (index, &(op, arg)) in slice.modifications[i].iter().enumerate() {
            let target = match op {
                0 | 1 => {
                    let delta = arg
                        .checked_add(1)
                        .filter(|&d| d <= max_num)
                        .ok_or_else(invalid)?;
                    predicted = if op == 0 {
                        (predicted + max_num - delta) % max_num
                    } else {
                        (predicted + delta) % max_num
                    };
                    (
                        false,
                        if predicted > current {
                            i64::from(predicted) - i64::from(max_num)
                        } else {
                            i64::from(predicted)
                        },
                    )
                }
                2 => (true, i64::from(arg)),
                _ => return Err(invalid()),
            };
            if index >= slice.active_refs[i] as usize
                || index > list.len()
                || !available.contains(&target)
            {
                return Err(invalid());
            }
            list.insert(index, target);
            let mut j = index + 1;
            while j < list.len() {
                if list[j] == target {
                    list.remove(j);
                } else {
                    j += 1;
                }
            }
        }
        if list.len() < slice.active_refs[i] as usize {
            return Err(invalid());
        }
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
            hdr: Default::default(),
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
            slices: Vec::new(),
            bitstream: vec![0, 0, 1, 0x65, 0x88],
            offsets: vec![0],
            slot: 1,
            references: Vec::new(),
            pts: 0,
            missing: false,
            keyframe: false,
            recovery: None,
            x264_build: None,
        }
    }
    #[test]
    fn destination_slot_held_only_for_output_cannot_be_overwritten() {
        let p = picture();
        let mut live = [false; 17];
        live[p.slot as usize] = true;
        assert!(p.references.is_empty());
        assert!(matches!(
            h264_picture(
                &p,
                &Limits {
                    bytes: 256,
                    slots: 17,
                    refs: 16
                },
                &live,
                &params()
            ),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn nonempty_b_reference_lists_still_reject_missing_entries_and_reordering_targets() {
        use rpv_core::{Demuxer, StreamKind};
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let mut d = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_h264::Parser::new(&info).unwrap();
        let params = parser.initial_params().unwrap();
        while let Some(pkt) = d.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            for e in parser.push(&pkt).unwrap() {
                if let rpv_h264::Event::Decode(p) = e {
                    if p.header.flags.is_intra() != 0 || p.references.is_empty() {
                        continue;
                    }
                    let mut slice =
                        rpv_h264::syntax::parse_slice(&p.bitstream[3..], &params.sps, &params.pps)
                            .unwrap();
                    let refs = &p.references[..1];
                    slice.kind = 1;
                    slice.active_refs = [2, 1];
                    slice.modifications = [Vec::new(), Vec::new()];
                    assert!(h264_lists_complete(&slice, &params, refs).is_err());
                    slice.active_refs = [1, 1];
                    slice.modifications[0] = vec![(2, 65535)];
                    assert!(h264_lists_complete(&slice, &params, refs).is_err());
                    return;
                }
            }
        }
        panic!("no predictive picture");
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

pub(crate) fn reference_sizes(
    width: u32,
    height: u32,
    slots: impl Iterator<Item = u8>,
    dimensions: &[Option<(u32, u32)>],
) -> Result<()> {
    for slot in slots {
        let (w, h) = dimensions
            .get(slot as usize)
            .copied()
            .flatten()
            .ok_or_else(|| Error::Invalid("reference dimensions unavailable".into()))?;
        if w == 0
            || h == 0
            || u64::from(width) * 2 < u64::from(w)
            || u64::from(height) * 2 < u64::from(h)
            || u64::from(width) > 16 * u64::from(w)
            || u64::from(height) > 16 * u64::from(h)
        {
            return Err(Error::Invalid("reference scaling limits".into()));
        }
    }
    Ok(())
}
#[cfg(test)]
mod scale_tests {
    use super::*;
    #[test]
    fn native_reference_scaling_checks_every_used_slot_and_both_axes() {
        let mut dimensions = [Some((320, 180)); 16];
        for (w, h) in [(641, 180), (19, 180), (320, 361), (320, 11)] {
            dimensions[7] = Some((w, h));
            assert!(reference_sizes(320, 180, [0, 7].into_iter(), &dimensions).is_err());
        }
        dimensions[7] = Some((640, 360));
        assert!(reference_sizes(320, 180, [0, 7].into_iter(), &dimensions).is_ok());
        dimensions[7] = None;
        assert!(reference_sizes(320, 180, [0, 7].into_iter(), &dimensions).is_err());
    }
}
