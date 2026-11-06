//! Native parameter structures borrow owned parser data only during the callback.
use crate::Params;
use ash::vk::native as s;

impl Params {
    pub fn with_std<T>(
        &self,
        f: impl FnOnce(&s::StdVideoH264SequenceParameterSet, &s::StdVideoH264PictureParameterSet) -> T,
    ) -> T {
        let a = &self.sps;
        let b = &self.pps;
        let vui = a.vui.as_ref().map(|v| {
            let mut flags = s::StdVideoH264SpsVuiFlags {
                _bitfield_align_1: [],
                _bitfield_1: s::__BindgenBitfieldUnit::new([0; 2]),
                __bindgen_padding_0: 0,
            };
            flags.set_aspect_ratio_info_present_flag((v.aspect != 0) as u32);
            flags.set_overscan_info_present_flag(v.overscan.is_some() as u32);
            flags.set_overscan_appropriate_flag(v.overscan.unwrap_or(false) as u32);
            flags.set_video_signal_type_present_flag(1);
            flags.set_video_full_range_flag(v.color.full_range as u32);
            flags.set_color_description_present_flag(v.colour_description as u32);
            flags.set_chroma_loc_info_present_flag(v.chroma_loc.is_some() as u32);
            flags.set_timing_info_present_flag(v.timing.is_some() as u32);
            flags.set_fixed_frame_rate_flag(v.timing.is_some_and(|t| t.2) as u32);
            flags.set_bitstream_restriction_flag(v.restriction as u32);
            flags.set_nal_hrd_parameters_present_flag(v.nal_hrd.is_some() as u32);
            flags.set_vcl_hrd_parameters_present_flag(v.vcl_hrd.is_some() as u32);
            let loc = v.chroma_loc.unwrap_or([0; 2]);
            let timing = v.timing.unwrap_or((0, 0, false));
            s::StdVideoH264SequenceParameterSetVui {
                flags,
                aspect_ratio_idc: v.aspect,
                sar_width: v.sar[0],
                sar_height: v.sar[1],
                video_format: v.video_format,
                colour_primaries: v.color.primaries,
                transfer_characteristics: v.color.transfer,
                matrix_coefficients: v.color.matrix,
                num_units_in_tick: timing.0,
                time_scale: timing.1,
                max_num_reorder_frames: v.reorder,
                max_dec_frame_buffering: v.max_dpb,
                chroma_sample_loc_type_top_field: loc[0],
                chroma_sample_loc_type_bottom_field: loc[1],
                reserved1: 0,
                pHrdParameters: v
                    .nal_hrd
                    .as_ref()
                    .or(v.vcl_hrd.as_ref())
                    .map_or(std::ptr::null(), |h| h),
            }
        });
        let mut flags = s::StdVideoH264SpsFlags {
            _bitfield_align_1: [],
            _bitfield_1: s::__BindgenBitfieldUnit::new([0; 2]),
            __bindgen_padding_0: 0,
        };
        flags.set_constraint_set0_flag((a.constraints >> 7 & 1) as u32);
        flags.set_constraint_set1_flag((a.constraints >> 6 & 1) as u32);
        flags.set_constraint_set2_flag((a.constraints >> 5 & 1) as u32);
        flags.set_constraint_set3_flag((a.constraints >> 4 & 1) as u32);
        flags.set_constraint_set4_flag((a.constraints >> 3 & 1) as u32);
        flags.set_constraint_set5_flag((a.constraints >> 2 & 1) as u32);
        flags.set_direct_8x8_inference_flag(a.direct_8x8 as u32);
        flags.set_mb_adaptive_frame_field_flag(a.mbaff as u32);
        flags.set_frame_mbs_only_flag(a.frame_only as u32);
        flags.set_delta_pic_order_always_zero_flag(a.delta_always_zero as u32);
        flags.set_separate_colour_plane_flag(a.separate_plane as u32);
        flags.set_gaps_in_frame_num_value_allowed_flag(a.gaps_allowed as u32);
        flags.set_qpprime_y_zero_transform_bypass_flag(a.qp_bypass as u32);
        flags.set_frame_cropping_flag(a.crop.iter().any(|&v| v != 0) as u32);
        flags.set_seq_scaling_matrix_present_flag(a.scaling_present as u32);
        flags.set_vui_parameters_present_flag(a.vui.is_some() as u32);
        let level = [
            10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62,
        ]
        .iter()
        .position(|&l| l == a.level)
        .map(|n| n as u32)
        .unwrap_or(s::StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_INVALID);
        let sps = s::StdVideoH264SequenceParameterSet {
            flags,
            profile_idc: a.profile,
            level_idc: level,
            chroma_format_idc: a.chroma,
            seq_parameter_set_id: a.id,
            bit_depth_luma_minus8: a.depth_luma - 8,
            bit_depth_chroma_minus8: a.depth_chroma - 8,
            log2_max_frame_num_minus4: a.log2_frame_num - 4,
            pic_order_cnt_type: a.poc_type,
            offset_for_non_ref_pic: a.offset_non_ref,
            offset_for_top_to_bottom_field: a.offset_top_bottom,
            log2_max_pic_order_cnt_lsb_minus4: a.log2_poc - 4,
            num_ref_frames_in_pic_order_cnt_cycle: a.offsets.len() as u8,
            max_num_ref_frames: a.max_refs,
            reserved1: 0,
            pic_width_in_mbs_minus1: a.width_mbs - 1,
            pic_height_in_map_units_minus1: a.height_map_units - 1,
            frame_crop_left_offset: a.crop[0],
            frame_crop_right_offset: a.crop[1],
            frame_crop_top_offset: a.crop[2],
            frame_crop_bottom_offset: a.crop[3],
            reserved2: 0,
            pOffsetForRefFrame: a.offsets.as_ptr(),
            pScalingLists: &a.scaling,
            pSequenceParameterSetVui: vui.as_ref().map_or(std::ptr::null(), |v| v),
        };
        let mut flags = s::StdVideoH264PpsFlags {
            _bitfield_align_1: [],
            _bitfield_1: s::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        };
        flags.set_transform_8x8_mode_flag(b.transform8 as u32);
        flags.set_redundant_pic_cnt_present_flag(b.redundant as u32);
        flags.set_constrained_intra_pred_flag(b.constrained_intra as u32);
        flags.set_deblocking_filter_control_present_flag(b.deblock as u32);
        flags.set_weighted_pred_flag(b.weighted as u32);
        flags.set_bottom_field_pic_order_in_frame_present_flag(b.bottom_poc as u32);
        flags.set_entropy_coding_mode_flag(b.entropy as u32);
        flags.set_pic_scaling_matrix_present_flag(b.scaling_present as u32);
        let pps = s::StdVideoH264PictureParameterSet {
            flags,
            seq_parameter_set_id: b.sps_id,
            pic_parameter_set_id: b.id,
            num_ref_idx_l0_default_active_minus1: b.default_refs[0] - 1,
            num_ref_idx_l1_default_active_minus1: b.default_refs[1] - 1,
            weighted_bipred_idc: b.weighted_bipred,
            pic_init_qp_minus26: b.init_qp,
            pic_init_qs_minus26: b.init_qs,
            chroma_qp_index_offset: b.chroma_qp,
            second_chroma_qp_index_offset: b.second_chroma_qp,
            pScalingLists: &b.scaling,
        };
        f(&sps, &pps)
    }
}
