//! CPU preflight runs both on event batches and at the native submission boundary.
use crate::validate::Limits;
use rpv_core::Result;
use rpv_hevc::{Params, Picture};
fn invalid() -> rpv_core::Error {
    rpv_core::Error::Invalid("HEVC native parameters, picture limits or reference mapping".into())
}
fn unsupported() -> rpv_core::Error {
    rpv_core::Error::Unsupported(
        "HEVC parameters are not representable by this native backend".into(),
    )
}
pub(crate) fn parameters(p: &Params) -> Result<()> {
    let a = &p.sps;
    let s = &a.data;
    let q = &p.pps;
    let b = &q.data;
    if a.chroma != 1
        || a.separate
        || !matches!(a.depth, 8 | 10)
        || s.bit_depth_chroma_minus8 != a.depth - 8
        || a.unsupported_extension
        || p.vps.unsupported_extension
        || q.unsupported_extension
        || q.nonconforming
        || s.flags.sps_scc_extension_flag() != 0
        || p.vps.hrd.len() > 1
        || a.rps.iter().any(|r| !r.native_complete)
        || a.profile.general_level_idc > 12
    {
        return Err(unsupported());
    }
    if matches!(a.profile.general_profile_idc, 1..=3)
        && (s.flags.transform_skip_rotation_enabled_flag() != 0
            || s.flags.transform_skip_context_enabled_flag() != 0
            || s.flags.implicit_rdpcm_enabled_flag() != 0
            || s.flags.explicit_rdpcm_enabled_flag() != 0
            || s.flags.extended_precision_processing_flag() != 0
            || s.flags.intra_smoothing_disabled_flag() != 0
            || s.flags.high_precision_offsets_enabled_flag() != 0
            || s.flags.persistent_rice_adaptation_enabled_flag() != 0
            || s.flags.cabac_bypass_alignment_enabled_flag() != 0
            || b.log2_max_transform_skip_block_size_minus2 != 0
            || b.flags.chroma_qp_offset_list_enabled_flag() != 0
            || b.flags.residual_adaptive_colour_transform_enabled_flag() != 0)
    {
        return Err(unsupported());
    }
    if a.id != s.sps_seq_parameter_set_id
        || a.vps_id != s.sps_video_parameter_set_id
        || a.vps_id != p.vps.data.vps_video_parameter_set_id
        || b.pps_seq_parameter_set_id != a.id
        || a.coded_width != s.pic_width_in_luma_samples
        || a.coded_height != s.pic_height_in_luma_samples
        || s.bit_depth_luma_minus8 != a.depth - 8
        || s.chroma_format_idc != a.chroma as u32
        || a.max_sub_layers > 6
        || s.sps_max_sub_layers_minus1 != a.max_sub_layers
        || a.coded_width == 0
        || a.coded_height == 0
        || a.coded_width > 65535
        || a.coded_height > 65535
        || b.num_tile_columns_minus1 > 19
        || b.num_tile_rows_minus1 > 21
        || s.num_short_term_ref_pic_sets as usize != a.rps.len()
        || s.num_long_term_ref_pics_sps > 32
        || s.log2_max_pic_order_cnt_lsb_minus4 > 12
    {
        return Err(invalid());
    }
    if s.log2_min_luma_coding_block_size_minus3 > 3
        || s.log2_diff_max_min_luma_coding_block_size > 3
        || s.log2_min_luma_transform_block_size_minus2 > 3
        || s.log2_diff_max_min_luma_transform_block_size > 3
    {
        return Err(invalid());
    }
    let min_cb = s.log2_min_luma_coding_block_size_minus3 + 3;
    if !a.coded_width.is_multiple_of(1 << min_cb) || !a.coded_height.is_multiple_of(1 << min_cb) {
        return Err(invalid());
    }
    let ctb_log = min_cb + s.log2_diff_max_min_luma_coding_block_size;
    let min_tb = s.log2_min_luma_transform_block_size_minus2 + 2;
    let max_tb = min_tb + s.log2_diff_max_min_luma_transform_block_size;
    if ctb_log > 6
        || min_tb >= min_cb
        || max_tb > 5
        || max_tb > ctb_log
        || s.max_transform_hierarchy_depth_inter > ctb_log - min_tb
        || s.max_transform_hierarchy_depth_intra > ctb_log - min_tb
        || b.diff_cu_qp_delta_depth > ctb_log - min_cb
        || b.log2_parallel_merge_level_minus2 > ctb_log - 2
        || b.log2_max_transform_skip_block_size_minus2 > 3
        || b.init_qp_minus26 < -26 - 6 * (a.depth as i8 - 8)
        || b.init_qp_minus26 > 25
    {
        return Err(rpv_core::Error::Invalid(format!(
            "HEVC transform/QP constraints: minCb={min_cb}, CTB={ctb_log}, minTb={min_tb}, maxTb={max_tb}, hierarchy={}/{}, cuDepth={}, merge={}, tskip={}, QP={}, level={}",
            s.max_transform_hierarchy_depth_inter,
            s.max_transform_hierarchy_depth_intra,
            b.diff_cu_qp_delta_depth,
            b.log2_parallel_merge_level_minus2,
            b.log2_max_transform_skip_block_size_minus2,
            b.init_qp_minus26,
            a.profile.general_level_idc
        )));
    }
    let x = a.crop[0]
        .checked_add(a.crop[1])
        .and_then(|v| v.checked_mul(2))
        .ok_or_else(invalid)?;
    let y = a.crop[2]
        .checked_add(a.crop[3])
        .and_then(|v| v.checked_mul(2))
        .ok_or_else(invalid)?;
    if a.coded_width.checked_sub(x) != Some(a.width)
        || a.coded_height.checked_sub(y) != Some(a.height)
        || a.width == 0
        || a.height == 0
        || a.crop
            != [
                s.conf_win_left_offset,
                s.conf_win_right_offset,
                s.conf_win_top_offset,
                s.conf_win_bottom_offset,
            ]
    {
        return Err(invalid());
    }
    if s.flags.pcm_enabled_flag() != 0
        && (s.pcm_sample_bit_depth_luma_minus1 >= a.depth
            || s.pcm_sample_bit_depth_chroma_minus1 >= a.depth
            || s.log2_min_pcm_luma_coding_block_size_minus3 > 2
            || s.log2_min_pcm_luma_coding_block_size_minus3 as u16
                + 3
                + s.log2_diff_max_min_pcm_luma_coding_block_size as u16
                > ctb_log as u16)
    {
        return Err(invalid());
    }
    for i in 0..=a.max_sub_layers as usize {
        if a.dpb.max_dec_pic_buffering_minus1[i] > 15
            || a.dpb.max_num_reorder_pics[i] > a.dpb.max_dec_pic_buffering_minus1[i]
        {
            return Err(invalid());
        }
    }
    if b.flags.tiles_enabled_flag() != 0 {
        let w = a.coded_width.div_ceil(1 << ctb_log);
        let h = a.coded_height.div_ceil(1 << ctb_log);
        if b.num_tile_columns_minus1 as u32 >= w || b.num_tile_rows_minus1 as u32 >= h {
            return Err(invalid());
        }
        if b.flags.uniform_spacing_flag() == 0 {
            let cw: u32 = b
                .column_width_minus1
                .iter()
                .take(b.num_tile_columns_minus1 as usize)
                .map(|&v| v as u32 + 1)
                .sum();
            let rh: u32 = b
                .row_height_minus1
                .iter()
                .take(b.num_tile_rows_minus1 as usize)
                .map(|&v| v as u32 + 1)
                .sum();
            if cw >= w || rh >= h {
                return Err(invalid());
            }
        }
    }
    let nonzero = |l: &ash::vk::native::StdVideoH265ScalingLists| {
        l.ScalingList4x4
            .iter()
            .flatten()
            .chain(l.ScalingList8x8.iter().flatten())
            .chain(l.ScalingList16x16.iter().flatten())
            .chain(l.ScalingList32x32.iter().flatten())
            .chain(l.ScalingListDCCoef16x16.iter())
            .chain(l.ScalingListDCCoef32x32.iter())
            .all(|&v| v != 0)
    };
    if (s.flags.scaling_list_enabled_flag() != 0 && !nonzero(&a.scaling))
        || q.scaling.as_ref().is_some_and(|v| !nonzero(v))
    {
        return Err(invalid());
    }
    Ok(())
}
pub(crate) fn picture(p: &Picture, limits: &Limits, live: &[bool], params: &Params) -> Result<()> {
    parameters(params)?;
    if p.slot as u32 >= limits.slots
        || p.slot as usize >= live.len()
        || live[p.slot as usize]
        || p.bitstream.is_empty()
        || p.bitstream.len() > limits.bytes
        || p.offsets.first() != Some(&0)
        || p.offsets.windows(2).any(|v| v[0] >= v[1])
        || p.references.len() > limits.refs as usize
        || p.header.sps_video_parameter_set_id != params.sps.vps_id
        || p.header.pps_seq_parameter_set_id != params.sps.id
        || p.header.pps_pic_parameter_set_id != params.pps.data.pps_pic_parameter_set_id
    {
        return Err(invalid());
    }
    if p.offsets.len() > rpv_hevc::slice::slice_limit(&params.sps)? {
        return Err(invalid());
    }
    let mut addresses = Vec::new();
    for (i, &offset) in p.offsets.iter().enumerate() {
        let at = offset as usize;
        let end = p
            .offsets
            .get(i + 1)
            .map_or(p.bitstream.len(), |&v| v as usize);
        if at.checked_add(5).is_none_or(|v| v >= end)
            || end > p.bitstream.len()
            || p.bitstream.get(at..at + 3) != Some(&[0, 0, 1][..])
        {
            return Err(invalid());
        }
        let h = rpv_hevc::slice::parse(&p.bitstream[at + 3..end], &params.sps, &params.pps)?;
        if addresses.contains(&h.address) {
            return Err(invalid());
        }
        addresses.push(h.address);
        if h.rps.as_ref().is_some_and(|r| !r.native_complete) {
            return Err(unsupported());
        }
        if !matches!(h.kind,0..=9|16..=21) {
            return Err(unsupported());
        }
        if h.slice_type < 2 && !h.dependent && p.references.is_empty() {
            return Err(invalid());
        }
        if p.header.flags.IdrPicFlag() != matches!(h.kind, 19 | 20) as u32
            || p.header.flags.IrapPicFlag() != matches!(h.kind, 16..=21) as u32
            || p.header.flags.IsReference() != 1
        {
            return Err(invalid());
        }
    }
    if p.incomplete_refs || p.missing {
        return Err(invalid());
    }
    for (i, (slot, info)) in p.references.iter().enumerate() {
        if *slot as u32 >= limits.slots
            || *slot == p.slot
            || !live.get(*slot as usize).copied().unwrap_or(false)
            || p.references[..i].iter().any(|r| r.0 == *slot)
            || info.flags.unused_for_reference() != 0
        {
            return Err(invalid());
        }
    }
    let mut selected = Vec::new();
    for (list, long, before) in [
        (&p.header.RefPicSetStCurrBefore, false, true),
        (&p.header.RefPicSetStCurrAfter, false, false),
        (&p.header.RefPicSetLtCurr, true, false),
    ] {
        let mut ended = false;
        for &slot in list {
            if slot == 255 {
                ended = true;
                continue;
            }
            if ended || selected.contains(&slot) {
                return Err(invalid());
            }
            let Some((_, info)) = p.references.iter().find(|r| r.0 == slot) else {
                return Err(invalid());
            };
            if (info.flags.used_for_long_term_reference() != 0) != long
                || (!long
                    && ((info.PicOrderCntVal < p.header.PicOrderCntVal) != before
                        || info.PicOrderCntVal == p.header.PicOrderCntVal))
            {
                return Err(invalid());
            }
            selected.push(slot);
        }
    }
    if selected.len() != p.references.len() {
        return Err(invalid());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    use std::sync::Arc;
    fn fixture() -> (Params, Picture) {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
        let mut d = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_hevc::Parser::new(&info).unwrap();
        let params = parser.initial_params().unwrap();
        while let Some(pkt) = d.read_packet().unwrap() {
            if pkt.stream == info.index {
                for e in parser.push(&pkt).unwrap() {
                    if let rpv_hevc::Event::Decode(p) = e {
                        return (params, p);
                    }
                }
            }
        }
        panic!("no HEVC picture");
    }
    #[test]
    fn repeated_slice_address_is_rejected_at_the_native_boundary() {
        let (params, mut p) = fixture();
        let bytes = p.bitstream.clone();
        p.offsets.push(bytes.len() as u32);
        p.bitstream.extend_from_slice(&bytes);
        assert!(
            picture(
                &p,
                &Limits {
                    bytes: 64 * 1024 * 1024,
                    slots: 16,
                    refs: 16
                },
                &[false; 16],
                &params
            )
            .is_err()
        );
    }
    #[test]
    fn coded_dimensions_must_be_multiples_of_the_minimum_coding_block() {
        let (base, _) = fixture();
        for width in [319, 318] {
            let mut p = base.clone();
            let s = Arc::make_mut(&mut p.sps);
            s.coded_width = width;
            s.data.pic_width_in_luma_samples = width;
            s.width = width - (s.crop[0] + s.crop[1]) * 2;
            assert!(matches!(parameters(&p), Err(rpv_core::Error::Invalid(_))));
        }
    }
    #[test]
    fn main_profiles_reject_range_extension_tools_but_allow_zero_extensions() {
        let (mut base, _) = fixture();
        Arc::make_mut(&mut base.sps)
            .data
            .flags
            .set_sps_range_extension_flag(1);
        assert!(parameters(&base).is_ok());
        let tools: [fn(&mut ash::vk::native::StdVideoH265SpsFlags, u32); 9] = [
            |f, v| f.set_transform_skip_rotation_enabled_flag(v),
            |f, v| f.set_transform_skip_context_enabled_flag(v),
            |f, v| f.set_implicit_rdpcm_enabled_flag(v),
            |f, v| f.set_explicit_rdpcm_enabled_flag(v),
            |f, v| f.set_extended_precision_processing_flag(v),
            |f, v| f.set_intra_smoothing_disabled_flag(v),
            |f, v| f.set_high_precision_offsets_enabled_flag(v),
            |f, v| f.set_persistent_rice_adaptation_enabled_flag(v),
            |f, v| f.set_cabac_bypass_alignment_enabled_flag(v),
        ];
        for set in tools {
            let mut p = base.clone();
            set(&mut Arc::make_mut(&mut p.sps).data.flags, 1);
            assert!(matches!(
                parameters(&p),
                Err(rpv_core::Error::Unsupported(_))
            ));
        }
        let mut p = base.clone();
        Arc::make_mut(&mut p.pps)
            .data
            .log2_max_transform_skip_block_size_minus2 = 1;
        assert!(parameters(&p).is_err());
    }
    #[test]
    fn absent_reference_is_recoverable_damage_not_unsupported_hardware() {
        let (params, mut p) = fixture();
        p.incomplete_refs = true;
        assert!(matches!(
            picture(
                &p,
                &Limits {
                    bytes: 64 * 1024 * 1024,
                    slots: 16,
                    refs: 16
                },
                &[false; 16],
                &params
            ),
            Err(rpv_core::Error::Invalid(_))
        ));
    }
    #[test]
    fn native_parameters_reject_unsupported_extensions_formats_and_invalid_tile_geometry() {
        let (base, _) = fixture();
        assert!(parameters(&base).is_ok());
        let mut p = base.clone();
        Arc::make_mut(&mut p.sps).chroma = 2;
        assert!(parameters(&p).is_err());
        let mut p = base.clone();
        Arc::make_mut(&mut p.sps).data.bit_depth_chroma_minus8 = 1;
        assert!(parameters(&p).is_err());
        let mut p = base.clone();
        Arc::make_mut(&mut p.pps).unsupported_extension = true;
        assert!(parameters(&p).is_err());
        let mut p = base.clone();
        Arc::make_mut(&mut p.pps).nonconforming = true;
        assert!(parameters(&p).is_err());
        let mut p = base.clone();
        let pps = Arc::make_mut(&mut p.pps);
        pps.data.flags.set_tiles_enabled_flag(1);
        pps.data.num_tile_columns_minus1 = 19;
        assert!(parameters(&p).is_err());
        let mut p = base;
        Arc::make_mut(&mut p.pps).data.pps_seq_parameter_set_id = 15;
        assert!(parameters(&p).is_err());
    }
    #[test]
    fn native_picture_rejects_bad_offsets_destination_slots_and_non_live_references() {
        let (params, base) = fixture();
        let limits = Limits {
            bytes: 64 * 1024 * 1024,
            slots: 16,
            refs: 16,
        };
        let live = [false; 16];
        assert!(picture(&base, &limits, &live, &params).is_ok());
        let mut p = base.clone();
        p.slot = 16;
        assert!(picture(&p, &limits, &live, &params).is_err());
        let mut p = base.clone();
        p.offsets = vec![1];
        assert!(picture(&p, &limits, &live, &params).is_err());
        let mut p = base.clone();
        p.offsets = vec![0, 0];
        assert!(picture(&p, &limits, &live, &params).is_err());
        let mut p = base.clone();
        p.incomplete_refs = true;
        assert!(picture(&p, &limits, &live, &params).is_err());
        let mut p = base.clone();
        p.header.RefPicSetStCurrBefore[0] = 15;
        assert!(picture(&p, &limits, &live, &params).is_err());
        let mut busy = live;
        busy[base.slot as usize] = true;
        assert!(picture(&base, &limits, &busy, &params).is_err());
        let mut p = base;
        p.header.pps_pic_parameter_set_id = 63;
        assert!(picture(&p, &limits, &live, &params).is_err());
    }
}
#[cfg(test)]
mod corpus {
    use super::*;
    use rpv_core::{Demuxer, Error, StreamKind};
    use rpv_hevc::Event;
    #[test]
    #[ignore = "CPU-only preflight of all HEVC conformance event batches before GPU submission"]
    fn all_representable_hevc_events_pass_native_preflight() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
        let (mut accepted, mut software, mut frames) = (0, 0, 0);
        let mut failures = Vec::new();
        for name in manifest
            .lines()
            .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
            .filter(|p| p.starts_with("test-data/conformance/hevc/") && !p.ends_with("/md5sum"))
        {
            if name.ends_with("/EXT_A_ericsson_3.bit")
                || name.ends_with("/TSUNEQBD_A_MAIN10_Technicolor_2.bit")
            {
                software += 1;
                continue;
            }
            let file = root.join(name);
            let result = (|| -> Result<usize> {
                let mut d = rpv_bridge::BridgeDemuxer::open(&file)?;
                let info = d
                    .streams()
                    .iter()
                    .find(|s| s.kind == StreamKind::Video)
                    .unwrap()
                    .clone();
                let mut parser = rpv_hevc::Parser::new(&info)?;
                let mut params = None;
                let mut live = [false; 16];
                let mut n = 0;
                while let Some(pkt) = d.read_packet()? {
                    if pkt.stream != info.index {
                        continue;
                    }
                    for e in parser.push(&pkt)? {
                        match e {
                            Event::Params(p) => {
                                parameters(&p).map_err(|e| match e {
                                    Error::Invalid(s) => {
                                        Error::Invalid(format!("parameter set: {s}"))
                                    }
                                    e => e,
                                })?;
                                params = Some(p);
                            }
                            Event::Decode(p) => {
                                picture(
                                    &p,
                                    &Limits {
                                        bytes: 64 * 1024 * 1024,
                                        slots: 16,
                                        refs: 16,
                                    },
                                    &live,
                                    params.as_ref().unwrap(),
                                )
                                .map_err(|e| match e {
                                    Error::Invalid(s) => Error::Invalid(format!(
                                        "picture slot={}, POC={}, refs={:?}, header={:?}: {s}",
                                        p.slot, p.header.PicOrderCntVal, p.references, p.header
                                    )),
                                    e => e,
                                })?;
                                live[p.slot as usize] = true;
                                n += 1;
                            }
                            Event::Output { slot, .. } => assert!(live[slot as usize]),
                            Event::Free { slot } => live[slot as usize] = false,
                        }
                    }
                }
                Ok(n)
            })();
            match result {
                Ok(n) => {
                    accepted += 1;
                    frames += n;
                }
                Err(Error::Unsupported(_)) => software += 1,
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }
        println!(
            "{accepted} files / {frames} pictures pass CPU native preflight; {software} software; {} errors",
            failures.len()
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(accepted > 0);
    }
}
