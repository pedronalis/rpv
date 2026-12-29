//! HEVC parameter syntax, with bounded Exp-Golomb values and no borrowed native pointers.
use ash::vk::native as n;
use rpv_core::{
    Error, Result,
    bits::{BitReader, unescape},
};
pub(crate) fn invalid(s: &str) -> Error {
    Error::Invalid(s.into())
}
pub(crate) fn bounded(r: &mut BitReader<'_>, max: u32) -> Result<u32> {
    let v = r.ue()?;
    if v > max {
        Err(invalid(&format!(
            "HEVC syntax value {v} exceeds bound {max} at bit {}",
            r.position()
        )))
    } else {
        Ok(v)
    }
}
fn skip(r: &mut BitReader<'_>, mut bits: u32) -> Result<()> {
    while bits > 0 {
        let count = bits.min(32);
        r.u(count)?;
        bits -= count;
    }
    Ok(())
}
pub(crate) fn nal_header(nal: &[u8]) -> Result<(u8, u8)> {
    if nal.len() < 2 || nal[0] & 0x80 != 0 || nal[1] & 7 == 0 {
        return Err(invalid("invalid HEVC NAL header"));
    }
    if (nal[0] & 1) != 0 || nal[1] >> 3 != 0 {
        return Err(Error::Unsupported("HEVC multilayer NAL".into()));
    }
    Ok(((nal[0] >> 1) & 63, (nal[1] & 7) - 1))
}
fn profile(r: &mut BitReader<'_>, layers: u8) -> Result<n::StdVideoH265ProfileTierLevel> {
    if r.u(2)? != 0 {
        return Err(Error::Unsupported("HEVC profile space".into()));
    }
    let mut flags = n::StdVideoH265ProfileTierLevelFlags {
        _bitfield_align_1: [],
        _bitfield_1: n::__BindgenBitfieldUnit::new([0; 1]),
        __bindgen_padding_0: [0; 3],
    };
    flags.set_general_tier_flag(r.u(1)?);
    let profile = r.u(5)?;
    r.u(32)?;
    flags.set_general_progressive_source_flag(r.u(1)?);
    flags.set_general_interlaced_source_flag(r.u(1)?);
    flags.set_general_non_packed_constraint_flag(r.u(1)?);
    flags.set_general_frame_only_constraint_flag(r.u(1)?);
    skip(r, 44)?;
    let raw_level = r.u(8)?;
    let levels = [30, 60, 63, 90, 93, 120, 123, 150, 153, 156, 180, 183, 186];
    let level = levels.iter().position(|&v| v == raw_level).map_or(
        n::StdVideoH265LevelIdc_STD_VIDEO_H265_LEVEL_IDC_INVALID,
        |v| v as u32,
    );
    let mut sub = Vec::new();
    for _ in 0..layers {
        sub.push((r.flag()?, r.flag()?));
    }
    if layers > 0 {
        skip(r, (8 - u32::from(layers)) * 2)?;
    }
    for (p, l) in sub {
        if p {
            skip(r, 88)?;
        }
        if l {
            r.u(8)?;
        }
    }
    Ok(n::StdVideoH265ProfileTierLevel {
        flags,
        general_profile_idc: profile,
        general_level_idc: level,
    })
}
#[derive(Clone, Debug)]
pub struct Sps {
    pub unsupported_extension: bool,
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub id: u8,
    pub vps_id: u8,
    pub chroma: u8,
    pub separate: bool,
    pub coded_width: u32,
    pub coded_height: u32,
    pub crop: [u32; 4],
    pub max_sub_layers: u8,
    pub profile: n::StdVideoH265ProfileTierLevel,
    pub data: crate::data::SpsData,
    pub dpb: n::StdVideoH265DecPicBufMgr,
    pub scaling: n::StdVideoH265ScalingLists,
    pub rps: Vec<crate::rps::Rps>,
    pub long_term: n::StdVideoH265LongTermRefPicsSps,
    pub vui: Option<crate::metadata::Vui>,
    pub palette: n::StdVideoH265PredictorPaletteEntries,
}
pub(crate) fn trailing(r: &mut BitReader<'_>) -> Result<()> {
    if !r.flag()? {
        return Err(invalid("HEVC RBSP has no stop bit"));
    }
    if r.bits_left() > 7 {
        return Err(invalid("HEVC RBSP has trailing data"));
    }
    while r.bits_left() != 0 {
        if r.flag()? {
            return Err(invalid("HEVC RBSP padding is nonzero"));
        }
    }
    Ok(())
}
fn extension_tail(r: &mut BitReader<'_>) -> Result<()> {
    let mut zeros = usize::MAX;
    while r.bits_left() > 0 {
        if r.flag()? {
            zeros = 0;
        } else {
            zeros = zeros.saturating_add(1);
        }
    }
    if zeros > 7 {
        return Err(invalid("HEVC extension has no RBSP stop bit"));
    }
    Ok(())
}
pub(crate) fn ordering(
    r: &mut BitReader<'_>,
    layers: u8,
    all: bool,
) -> Result<n::StdVideoH265DecPicBufMgr> {
    let mut d = n::StdVideoH265DecPicBufMgr {
        max_latency_increase_plus1: [0; 7],
        max_dec_pic_buffering_minus1: [0; 7],
        max_num_reorder_pics: [0; 7],
    };
    let start = if all { 0 } else { layers as usize };
    for i in start..=layers as usize {
        d.max_dec_pic_buffering_minus1[i] = bounded(r, 15)? as u8;
        d.max_num_reorder_pics[i] = bounded(r, d.max_dec_pic_buffering_minus1[i] as u32)? as u8;
        d.max_latency_increase_plus1[i] = r.ue()?;
    }
    for i in 0..start {
        d.max_dec_pic_buffering_minus1[i] = d.max_dec_pic_buffering_minus1[start];
        d.max_num_reorder_pics[i] = d.max_num_reorder_pics[start];
        d.max_latency_increase_plus1[i] = d.max_latency_increase_plus1[start];
    }
    Ok(d)
}
pub fn sps(nal: &[u8]) -> Result<Sps> {
    if nal.len() > 1024 * 1024 || nal_header(nal)?.0 != 33 {
        return Err(invalid("invalid HEVC SPS"));
    }
    let rbsp = unescape(&nal[2..]);
    let mut r = BitReader::new(&rbsp);
    let mut data = crate::data::SpsData::default();
    let vps_id = r.u(4)? as u8;
    let max_sub_layers = r.u(3)? as u8;
    if max_sub_layers > 6 {
        return Err(invalid("too many HEVC sublayers"));
    }
    data.flags.set_sps_temporal_id_nesting_flag(r.u(1)?);
    let profile = profile(&mut r, max_sub_layers)?;
    let id = bounded(&mut r, 15)? as u8;
    let chroma = bounded(&mut r, 3)? as u8;
    let separate = chroma == 3 && r.flag()?;
    data.flags.set_separate_colour_plane_flag(separate as u32);
    let coded_width = bounded(&mut r, 65535)?;
    let coded_height = bounded(&mut r, 65535)?;
    let mut crop = [0; 4];
    data.flags.set_conformance_window_flag(r.u(1)?);
    if data.flags.conformance_window_flag() != 0 {
        for c in &mut crop {
            *c = bounded(&mut r, 65535)?;
        }
    }
    let depth = 8 + bounded(&mut r, 8)? as u8;
    data.bit_depth_chroma_minus8 = bounded(&mut r, 8)? as u8;
    let sx = if chroma == 1 || chroma == 2 { 2 } else { 1 };
    let sy = if chroma == 1 { 2 } else { 1 };
    let width = coded_width
        .checked_sub((crop[0] + crop[1]) * sx)
        .filter(|&v| v > 0)
        .ok_or_else(|| invalid("HEVC horizontal crop exceeds picture"))?;
    let height = coded_height
        .checked_sub((crop[2] + crop[3]) * sy)
        .filter(|&v| v > 0)
        .ok_or_else(|| invalid("HEVC vertical crop exceeds picture"))?;
    data.chroma_format_idc = chroma as u32;
    data.pic_width_in_luma_samples = coded_width;
    data.pic_height_in_luma_samples = coded_height;
    data.sps_video_parameter_set_id = vps_id;
    data.sps_max_sub_layers_minus1 = max_sub_layers;
    data.sps_seq_parameter_set_id = id;
    data.bit_depth_luma_minus8 = depth - 8;
    [
        data.conf_win_left_offset,
        data.conf_win_right_offset,
        data.conf_win_top_offset,
        data.conf_win_bottom_offset,
    ] = crop;
    data.log2_max_pic_order_cnt_lsb_minus4 = bounded(&mut r, 12)? as u8;
    data.flags
        .set_sps_sub_layer_ordering_info_present_flag(r.u(1)?);
    let dpb = ordering(
        &mut r,
        max_sub_layers,
        data.flags.sps_sub_layer_ordering_info_present_flag() != 0,
    )?;
    data.log2_min_luma_coding_block_size_minus3 = bounded(&mut r, 3)? as u8;
    let min_cb = 1u32 << (data.log2_min_luma_coding_block_size_minus3 + 3);
    if !coded_width.is_multiple_of(min_cb) || !coded_height.is_multiple_of(min_cb) {
        return Err(invalid(
            "HEVC coded dimensions must be multiples of MinCbSizeY",
        ));
    }
    data.log2_diff_max_min_luma_coding_block_size = bounded(
        &mut r,
        3 - data.log2_min_luma_coding_block_size_minus3 as u32,
    )? as u8;
    data.log2_min_luma_transform_block_size_minus2 = bounded(&mut r, 3)? as u8;
    data.log2_diff_max_min_luma_transform_block_size = bounded(
        &mut r,
        3 - data.log2_min_luma_transform_block_size_minus2 as u32,
    )? as u8;
    data.max_transform_hierarchy_depth_inter = bounded(&mut r, 5)? as u8;
    data.max_transform_hierarchy_depth_intra = bounded(&mut r, 5)? as u8;
    data.flags.set_scaling_list_enabled_flag(r.u(1)?);
    let mut scaling = crate::scaling::defaults();
    if data.flags.scaling_list_enabled_flag() != 0 {
        data.flags.set_sps_scaling_list_data_present_flag(r.u(1)?);
        if data.flags.sps_scaling_list_data_present_flag() != 0 {
            scaling = crate::scaling::parse(&mut r)?;
        }
    }
    data.flags.set_amp_enabled_flag(r.u(1)?);
    data.flags.set_sample_adaptive_offset_enabled_flag(r.u(1)?);
    data.flags.set_pcm_enabled_flag(r.u(1)?);
    if data.flags.pcm_enabled_flag() != 0 {
        data.pcm_sample_bit_depth_luma_minus1 = r.u(4)? as u8;
        data.pcm_sample_bit_depth_chroma_minus1 = r.u(4)? as u8;
        data.log2_min_pcm_luma_coding_block_size_minus3 = bounded(&mut r, 2)? as u8;
        data.log2_diff_max_min_pcm_luma_coding_block_size = bounded(&mut r, 2)? as u8;
        data.flags.set_pcm_loop_filter_disabled_flag(r.u(1)?);
    }
    data.num_short_term_ref_pic_sets = bounded(&mut r, 64)? as u8;
    let mut rps = Vec::new();
    for _ in 0..data.num_short_term_ref_pic_sets {
        rps.push(crate::rps::parse(&mut r, &rps, false)?);
    }
    data.flags.set_long_term_ref_pics_present_flag(r.u(1)?);
    let mut long_term = n::StdVideoH265LongTermRefPicsSps {
        used_by_curr_pic_lt_sps_flag: 0,
        lt_ref_pic_poc_lsb_sps: [0; 32],
    };
    if data.flags.long_term_ref_pics_present_flag() != 0 {
        data.num_long_term_ref_pics_sps = bounded(&mut r, 32)? as u8;
        for i in 0..data.num_long_term_ref_pics_sps as usize {
            long_term.lt_ref_pic_poc_lsb_sps[i] =
                r.u(data.log2_max_pic_order_cnt_lsb_minus4 as u32 + 4)?;
            long_term.used_by_curr_pic_lt_sps_flag |= r.u(1)? << i;
        }
    }
    data.flags.set_sps_temporal_mvp_enabled_flag(r.u(1)?);
    data.flags.set_strong_intra_smoothing_enabled_flag(r.u(1)?);
    data.flags.set_vui_parameters_present_flag(r.u(1)?);
    let vui = if data.flags.vui_parameters_present_flag() != 0 {
        Some(crate::metadata::vui(&mut r, max_sub_layers)?)
    } else {
        None
    };
    data.flags.set_sps_extension_present_flag(r.u(1)?);
    let mut multi = false;
    let mut three = false;
    let mut future = 0;
    if data.flags.sps_extension_present_flag() != 0 {
        data.flags.set_sps_range_extension_flag(r.u(1)?);
        multi = r.flag()?;
        three = r.flag()?;
        data.flags.set_sps_scc_extension_flag(r.u(1)?);
        future = r.u(4)?;
    }
    if data.flags.sps_range_extension_flag() != 0 {
        data.flags.set_transform_skip_rotation_enabled_flag(r.u(1)?);
        data.flags.set_transform_skip_context_enabled_flag(r.u(1)?);
        data.flags.set_implicit_rdpcm_enabled_flag(r.u(1)?);
        data.flags.set_explicit_rdpcm_enabled_flag(r.u(1)?);
        data.flags.set_extended_precision_processing_flag(r.u(1)?);
        data.flags.set_intra_smoothing_disabled_flag(r.u(1)?);
        data.flags.set_high_precision_offsets_enabled_flag(r.u(1)?);
        data.flags
            .set_persistent_rice_adaptation_enabled_flag(r.u(1)?);
        data.flags.set_cabac_bypass_alignment_enabled_flag(r.u(1)?);
    }
    if multi {
        r.flag()?;
    }
    if three {
        return Err(Error::Unsupported("HEVC 3D SPS".into()));
    }
    let mut palette = n::StdVideoH265PredictorPaletteEntries {
        PredictorPaletteEntries: [[0; 128]; 3],
    };
    if data.flags.sps_scc_extension_flag() != 0 {
        data.flags.set_sps_curr_pic_ref_enabled_flag(r.u(1)?);
        data.flags.set_palette_mode_enabled_flag(r.u(1)?);
        if data.flags.palette_mode_enabled_flag() != 0 {
            data.palette_max_size = bounded(&mut r, 64)? as u8;
            data.delta_palette_max_predictor_size =
                bounded(&mut r, 128 - data.palette_max_size as u32)? as u8;
            data.flags
                .set_sps_palette_predictor_initializers_present_flag(r.u(1)?);
            if data.flags.sps_palette_predictor_initializers_present_flag() != 0 {
                data.sps_num_palette_predictor_initializers_minus1 = bounded(&mut r, 127)? as u8;
                let comps = if chroma == 0 { 1 } else { 3 };
                let inits = data.sps_num_palette_predictor_initializers_minus1 as usize + 1;
                for (c, entries) in palette
                    .PredictorPaletteEntries
                    .iter_mut()
                    .take(comps)
                    .enumerate()
                {
                    let bits = if c == 0 {
                        depth as u32
                    } else {
                        data.bit_depth_chroma_minus8 as u32 + 8
                    };
                    for entry in entries.iter_mut().take(inits) {
                        *entry = r.u(bits)? as u16;
                    }
                }
            }
        }
        data.motion_vector_resolution_control_idc = r.u(2)? as u8;
        data.flags
            .set_intra_boundary_filtering_disabled_flag(r.u(1)?);
    }
    if future != 0 {
        extension_tail(&mut r)?;
    } else {
        trailing(&mut r)?;
    }
    Ok(Sps {
        unsupported_extension: multi || three,
        width,
        height,
        depth,
        id,
        vps_id,
        chroma,
        separate,
        coded_width,
        coded_height,
        crop,
        max_sub_layers,
        profile,
        data,
        dpb,
        scaling,
        rps,
        long_term,
        vui,
        palette,
    })
}
#[derive(Clone, Debug)]
pub struct Vps {
    pub unsupported_extension: bool,
    pub data: crate::data::VpsData,
    pub profile: n::StdVideoH265ProfileTierLevel,
    pub dpb: n::StdVideoH265DecPicBufMgr,
    pub hrd: Vec<crate::metadata::Hrd>,
}
#[derive(Clone, Debug)]
pub struct Pps {
    pub unsupported_extension: bool,
    pub nonconforming: bool,
    pub data: crate::data::PpsData,
    pub scaling: Option<n::StdVideoH265ScalingLists>,
    pub palette: n::StdVideoH265PredictorPaletteEntries,
}
pub fn vps(nal: &[u8]) -> Result<Vps> {
    if nal.len() > 1024 * 1024 || nal_header(nal)?.0 != 32 {
        return Err(invalid("invalid HEVC VPS"));
    }
    let rbsp = unescape(&nal[2..]);
    let mut r = BitReader::new(&rbsp);
    let mut data = crate::data::VpsData {
        vps_video_parameter_set_id: r.u(4)? as u8,
        ..Default::default()
    };
    let base_flags = r.u(2)?;
    let max_layers = r.u(6)?;
    let layers = r.u(3)? as u8;
    if layers > 6 {
        return Err(invalid("too many VPS sublayers"));
    }
    data.vps_max_sub_layers_minus1 = layers;
    data.flags.set_vps_temporal_id_nesting_flag(r.u(1)?);
    if r.u(16)? != 65535 {
        return Err(invalid("HEVC VPS reserved bits"));
    }
    let profile = profile(&mut r, layers)?;
    data.flags
        .set_vps_sub_layer_ordering_info_present_flag(r.u(1)?);
    let dpb = ordering(
        &mut r,
        layers,
        data.flags.vps_sub_layer_ordering_info_present_flag() != 0,
    )?;
    let max_layer_id = r.u(6)?;
    let layer_sets = bounded(&mut r, 1023)?;
    for _ in 0..layer_sets {
        skip(&mut r, max_layer_id + 1)?;
    }
    data.flags.set_vps_timing_info_present_flag(r.u(1)?);
    let mut hrd = Vec::new();
    if data.flags.vps_timing_info_present_flag() != 0 {
        data.vps_num_units_in_tick = r.u(32)?;
        data.vps_time_scale = r.u(32)?;
        data.flags.set_vps_poc_proportional_to_timing_flag(r.u(1)?);
        if data.flags.vps_poc_proportional_to_timing_flag() != 0 {
            data.vps_num_ticks_poc_diff_one_minus1 = r.ue()?;
        }
        let count = bounded(&mut r, 1024)?;
        for i in 0..count {
            bounded(&mut r, layer_sets)?;
            let common = i == 0 || r.flag()?;
            let inherited = if common { None } else { hrd.last() };
            hrd.push(crate::metadata::hrd(&mut r, layers, inherited)?);
        }
    }
    let extension = r.flag()?;
    if extension {
        extension_tail(&mut r)?;
    } else {
        trailing(&mut r)?;
    }
    Ok(Vps {
        unsupported_extension: base_flags != 3 || extension || max_layers != 0 || max_layer_id != 0,
        data,
        profile,
        dpb,
        hrd,
    })
}
fn signed(r: &mut BitReader<'_>, lo: i32, hi: i32) -> Result<i8> {
    let v = r.se()?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid("HEVC signed value exceeds range"));
    }
    Ok(v as i8)
}
pub fn pps(nal: &[u8]) -> Result<Pps> {
    parse_pps(nal, true)
}
pub fn pps_with_sps(nal: &[u8], sps: &Sps) -> Result<Pps> {
    parse_pps(nal, sps.profile.general_profile_idc >= 4)
}
fn parse_pps(nal: &[u8], range_profile: bool) -> Result<Pps> {
    if nal.len() > 1024 * 1024 || nal_header(nal)?.0 != 34 {
        return Err(invalid("invalid HEVC PPS"));
    }
    let rbsp = unescape(&nal[2..]);
    let mut r = BitReader::new(&rbsp);
    let mut data = crate::data::PpsData {
        pps_pic_parameter_set_id: bounded(&mut r, 63)? as u8,
        pps_seq_parameter_set_id: bounded(&mut r, 15)? as u8,
        ..Default::default()
    };
    data.flags
        .set_dependent_slice_segments_enabled_flag(r.u(1)?);
    data.flags.set_output_flag_present_flag(r.u(1)?);
    data.num_extra_slice_header_bits = r.u(3)? as u8;
    data.flags.set_sign_data_hiding_enabled_flag(r.u(1)?);
    data.flags.set_cabac_init_present_flag(r.u(1)?);
    data.num_ref_idx_l0_default_active_minus1 = bounded(&mut r, 14)? as u8;
    data.num_ref_idx_l1_default_active_minus1 = bounded(&mut r, 14)? as u8;
    data.init_qp_minus26 = signed(&mut r, -74, 25)?;
    data.flags.set_constrained_intra_pred_flag(r.u(1)?);
    data.flags.set_transform_skip_enabled_flag(r.u(1)?);
    data.flags.set_cu_qp_delta_enabled_flag(r.u(1)?);
    if data.flags.cu_qp_delta_enabled_flag() != 0 {
        data.diff_cu_qp_delta_depth = bounded(&mut r, 6)? as u8;
    }
    data.pps_cb_qp_offset = signed(&mut r, -12, 12)?;
    data.pps_cr_qp_offset = signed(&mut r, -12, 12)?;
    data.flags
        .set_pps_slice_chroma_qp_offsets_present_flag(r.u(1)?);
    data.flags.set_weighted_pred_flag(r.u(1)?);
    data.flags.set_weighted_bipred_flag(r.u(1)?);
    data.flags.set_transquant_bypass_enabled_flag(r.u(1)?);
    data.flags.set_tiles_enabled_flag(r.u(1)?);
    data.flags.set_entropy_coding_sync_enabled_flag(r.u(1)?);
    data.flags.set_uniform_spacing_flag(1);
    data.flags.set_loop_filter_across_tiles_enabled_flag(1);
    if data.flags.tiles_enabled_flag() != 0 {
        data.num_tile_columns_minus1 = bounded(&mut r, 19)? as u8;
        data.num_tile_rows_minus1 = bounded(&mut r, 21)? as u8;
        data.flags.set_uniform_spacing_flag(r.u(1)?);
        if data.flags.uniform_spacing_flag() == 0 {
            for i in 0..data.num_tile_columns_minus1 as usize {
                data.column_width_minus1[i] = bounded(&mut r, 65535)? as u16;
            }
            for i in 0..data.num_tile_rows_minus1 as usize {
                data.row_height_minus1[i] = bounded(&mut r, 65535)? as u16;
            }
        }
        data.flags
            .set_loop_filter_across_tiles_enabled_flag(r.u(1)?);
    }
    data.flags
        .set_pps_loop_filter_across_slices_enabled_flag(r.u(1)?);
    data.flags
        .set_deblocking_filter_control_present_flag(r.u(1)?);
    if data.flags.deblocking_filter_control_present_flag() != 0 {
        data.flags
            .set_deblocking_filter_override_enabled_flag(r.u(1)?);
        data.flags.set_pps_deblocking_filter_disabled_flag(r.u(1)?);
        if data.flags.pps_deblocking_filter_disabled_flag() == 0 {
            data.pps_beta_offset_div2 = signed(&mut r, -6, 6)?;
            data.pps_tc_offset_div2 = signed(&mut r, -6, 6)?;
        }
    }
    data.flags.set_pps_scaling_list_data_present_flag(r.u(1)?);
    let scaling = if data.flags.pps_scaling_list_data_present_flag() != 0 {
        Some(crate::scaling::parse(&mut r)?)
    } else {
        None
    };
    data.flags.set_lists_modification_present_flag(r.u(1)?);
    data.log2_parallel_merge_level_minus2 = bounded(&mut r, 4)? as u8;
    data.flags
        .set_slice_segment_header_extension_present_flag(r.u(1)?);
    data.flags.set_pps_extension_present_flag(r.u(1)?);
    let (mut multi, mut three, mut scc, mut future) = (false, false, false, 0);
    if data.flags.pps_extension_present_flag() != 0 {
        data.flags.set_pps_range_extension_flag(r.u(1)?);
        multi = r.flag()?;
        three = r.flag()?;
        scc = r.flag()?;
        future = r.u(4)?;
    }
    let opaque = multi || three || (!range_profile && data.flags.pps_range_extension_flag() != 0);
    if range_profile && data.flags.pps_range_extension_flag() != 0 {
        if data.flags.transform_skip_enabled_flag() != 0 {
            data.log2_max_transform_skip_block_size_minus2 = bounded(&mut r, 6)? as u8;
        }
        data.flags
            .set_cross_component_prediction_enabled_flag(r.u(1)?);
        data.flags.set_chroma_qp_offset_list_enabled_flag(r.u(1)?);
        if data.flags.chroma_qp_offset_list_enabled_flag() != 0 {
            data.diff_cu_chroma_qp_offset_depth = bounded(&mut r, 6)? as u8;
            data.chroma_qp_offset_list_len_minus1 = bounded(&mut r, 5)? as u8;
            for i in 0..=data.chroma_qp_offset_list_len_minus1 as usize {
                data.cb_qp_offset_list[i] = signed(&mut r, -12, 12)?;
                data.cr_qp_offset_list[i] = signed(&mut r, -12, 12)?;
            }
        }
        data.log2_sao_offset_scale_luma = bounded(&mut r, 6)? as u8;
        data.log2_sao_offset_scale_chroma = bounded(&mut r, 6)? as u8;
    }

    let mut palette = n::StdVideoH265PredictorPaletteEntries {
        PredictorPaletteEntries: [[0; 128]; 3],
    };
    if scc && !opaque {
        data.flags.set_pps_curr_pic_ref_enabled_flag(r.u(1)?);
        data.flags
            .set_residual_adaptive_colour_transform_enabled_flag(r.u(1)?);
        if data.flags.residual_adaptive_colour_transform_enabled_flag() != 0 {
            data.flags
                .set_pps_slice_act_qp_offsets_present_flag(r.u(1)?);
            data.pps_act_y_qp_offset_plus5 = signed(&mut r, -7, 17)?;
            data.pps_act_cb_qp_offset_plus5 = signed(&mut r, -7, 17)?;
            data.pps_act_cr_qp_offset_plus3 = signed(&mut r, -9, 15)?;
        }
        data.flags
            .set_pps_palette_predictor_initializers_present_flag(r.u(1)?);
        if data.flags.pps_palette_predictor_initializers_present_flag() != 0 {
            data.pps_num_palette_predictor_initializers = bounded(&mut r, 128)? as u8;
            if data.pps_num_palette_predictor_initializers > 0 {
                data.flags.set_monochrome_palette_flag(r.u(1)?);
                data.luma_bit_depth_entry_minus8 = bounded(&mut r, 8)? as u8;
                if data.flags.monochrome_palette_flag() == 0 {
                    data.chroma_bit_depth_entry_minus8 = bounded(&mut r, 8)? as u8;
                }
                let comps = if data.flags.monochrome_palette_flag() != 0 {
                    1
                } else {
                    3
                };
                let inits = data.pps_num_palette_predictor_initializers as usize;
                for (c, entries) in palette
                    .PredictorPaletteEntries
                    .iter_mut()
                    .take(comps)
                    .enumerate()
                {
                    let bits = if c == 0 {
                        data.luma_bit_depth_entry_minus8 as u32 + 8
                    } else {
                        data.chroma_bit_depth_entry_minus8 as u32 + 8
                    };
                    for entry in entries.iter_mut().take(inits) {
                        *entry = r.u(bits)? as u16;
                    }
                }
            }
        }
    }
    if future != 0 || multi || three {
        extension_tail(&mut r)?;
    } else {
        trailing(&mut r)?;
    }
    Ok(Pps {
        unsupported_extension: opaque,
        nonconforming: data.log2_max_transform_skip_block_size_minus2 > 3,
        data,
        scaling,
        palette,
    })
}
