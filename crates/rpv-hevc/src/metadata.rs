//! VUI and HRD syntax (H.265 Annex E), kept owned until a native call.
use crate::{
    data::{HrdData, VuiData},
    syntax::{bounded, invalid},
};
use ash::vk::native as n;
use rpv_core::{Result, bits::BitReader};
#[derive(Clone, Debug)]
pub struct Hrd {
    pub data: HrdData,
    pub nal: Vec<n::StdVideoH265SubLayerHrdParameters>,
    pub vcl: Vec<n::StdVideoH265SubLayerHrdParameters>,
}
#[derive(Clone, Debug)]
pub struct Vui {
    pub data: VuiData,
    pub hrd: Option<Hrd>,
}
pub fn hrd(r: &mut BitReader<'_>, layers: u8, inherited: Option<&Hrd>) -> Result<Hrd> {
    let mut out = Hrd {
        data: inherited.map(|v| v.data.clone()).unwrap_or_default(),
        nal: Vec::new(),
        vcl: Vec::new(),
    };
    let h = &mut out.data;
    if inherited.is_none() {
        h.flags.set_nal_hrd_parameters_present_flag(r.u(1)?);
        h.flags.set_vcl_hrd_parameters_present_flag(r.u(1)?);
        if h.flags.nal_hrd_parameters_present_flag() != 0
            || h.flags.vcl_hrd_parameters_present_flag() != 0
        {
            h.flags.set_sub_pic_hrd_params_present_flag(r.u(1)?);
            if h.flags.sub_pic_hrd_params_present_flag() != 0 {
                h.tick_divisor_minus2 = r.u(8)? as u8;
                h.du_cpb_removal_delay_increment_length_minus1 = r.u(5)? as u8;
                h.flags
                    .set_sub_pic_cpb_params_in_pic_timing_sei_flag(r.u(1)?);
                h.dpb_output_delay_du_length_minus1 = r.u(5)? as u8;
            }
            h.bit_rate_scale = r.u(4)? as u8;
            h.cpb_size_scale = r.u(4)? as u8;
            if h.flags.sub_pic_hrd_params_present_flag() != 0 {
                h.cpb_size_du_scale = r.u(4)? as u8;
            }
            h.initial_cpb_removal_delay_length_minus1 = r.u(5)? as u8;
            h.au_cpb_removal_delay_length_minus1 = r.u(5)? as u8;
            h.dpb_output_delay_length_minus1 = r.u(5)? as u8;
        }
    }
    let (mut general, mut within, mut low) = (0, 0, 0);
    for i in 0..=layers as usize {
        let g = r.flag()?;
        let w = g || r.flag()?;
        let l = if w {
            h.elemental_duration_in_tc_minus1[i] = bounded(r, 65535)? as u16;
            false
        } else {
            r.flag()?
        };
        general |= (g as u32) << i;
        within |= (w as u32) << i;
        low |= (l as u32) << i;
        let count = if l { 0 } else { bounded(r, 31)? as u8 };
        h.cpb_cnt_minus1[i] = count;
        let sub = h.flags.sub_pic_hrd_params_present_flag() != 0;
        if h.flags.nal_hrd_parameters_present_flag() != 0 {
            out.nal.push(sub_hrd(r, count, sub)?);
        }
        if h.flags.vcl_hrd_parameters_present_flag() != 0 {
            out.vcl.push(sub_hrd(r, count, sub)?);
        }
    }
    h.flags.set_fixed_pic_rate_general_flag(general);
    h.flags.set_fixed_pic_rate_within_cvs_flag(within);
    h.flags.set_low_delay_hrd_flag(low);
    Ok(out)
}
fn sub_hrd(
    r: &mut BitReader<'_>,
    count: u8,
    sub: bool,
) -> Result<n::StdVideoH265SubLayerHrdParameters> {
    let mut h = n::StdVideoH265SubLayerHrdParameters {
        bit_rate_value_minus1: [0; 32],
        cpb_size_value_minus1: [0; 32],
        cpb_size_du_value_minus1: [0; 32],
        bit_rate_du_value_minus1: [0; 32],
        cbr_flag: 0,
    };
    for i in 0..=count as usize {
        h.bit_rate_value_minus1[i] = r.ue()?;
        h.cpb_size_value_minus1[i] = r.ue()?;
        if sub {
            h.cpb_size_du_value_minus1[i] = r.ue()?;
            h.bit_rate_du_value_minus1[i] = r.ue()?;
        }
        h.cbr_flag |= r.u(1)? << i;
    }
    Ok(h)
}
pub fn vui(r: &mut BitReader<'_>, layers: u8) -> Result<Vui> {
    let mut v = VuiData {
        video_format: 5,
        colour_primaries: 2,
        transfer_characteristics: 2,
        matrix_coeffs: 2,
        ..Default::default()
    };
    v.flags.set_aspect_ratio_info_present_flag(r.u(1)?);
    if v.flags.aspect_ratio_info_present_flag() != 0 {
        v.aspect_ratio_idc = r.u(8)?;
        if v.aspect_ratio_idc == 255 {
            v.sar_width = r.u(16)? as u16;
            v.sar_height = r.u(16)? as u16;
            if v.sar_width == 0 || v.sar_height == 0 {
                return Err(invalid("HEVC SAR is zero"));
            }
        }
    }
    v.flags.set_overscan_info_present_flag(r.u(1)?);
    if v.flags.overscan_info_present_flag() != 0 {
        v.flags.set_overscan_appropriate_flag(r.u(1)?);
    }
    v.flags.set_video_signal_type_present_flag(r.u(1)?);
    if v.flags.video_signal_type_present_flag() != 0 {
        v.video_format = r.u(3)? as u8;
        v.flags.set_video_full_range_flag(r.u(1)?);
        v.flags.set_colour_description_present_flag(r.u(1)?);
        if v.flags.colour_description_present_flag() != 0 {
            v.colour_primaries = r.u(8)? as u8;
            v.transfer_characteristics = r.u(8)? as u8;
            v.matrix_coeffs = r.u(8)? as u8;
        }
    }
    v.flags.set_chroma_loc_info_present_flag(r.u(1)?);
    if v.flags.chroma_loc_info_present_flag() != 0 {
        v.chroma_sample_loc_type_top_field = bounded(r, 5)? as u8;
        v.chroma_sample_loc_type_bottom_field = bounded(r, 5)? as u8;
    }
    v.flags.set_neutral_chroma_indication_flag(r.u(1)?);
    v.flags.set_field_seq_flag(r.u(1)?);
    v.flags.set_frame_field_info_present_flag(r.u(1)?);
    v.flags.set_default_display_window_flag(r.u(1)?);
    if v.flags.default_display_window_flag() != 0 {
        v.def_disp_win_left_offset = bounded(r, 65535)? as u16;
        v.def_disp_win_right_offset = bounded(r, 65535)? as u16;
        v.def_disp_win_top_offset = bounded(r, 65535)? as u16;
        v.def_disp_win_bottom_offset = bounded(r, 65535)? as u16;
    }
    v.flags.set_vui_timing_info_present_flag(r.u(1)?);
    let mut timing = None;
    if v.flags.vui_timing_info_present_flag() != 0 {
        v.vui_num_units_in_tick = r.u(32)?;
        v.vui_time_scale = r.u(32)?;
        v.flags.set_vui_poc_proportional_to_timing_flag(r.u(1)?);
        if v.flags.vui_poc_proportional_to_timing_flag() != 0 {
            v.vui_num_ticks_poc_diff_one_minus1 = r.ue()?;
        }
        v.flags.set_vui_hrd_parameters_present_flag(r.u(1)?);
        if v.flags.vui_hrd_parameters_present_flag() != 0 {
            timing = Some(hrd(r, layers, None)?);
        }
    }
    v.flags.set_bitstream_restriction_flag(r.u(1)?);
    if v.flags.bitstream_restriction_flag() != 0 {
        v.flags.set_tiles_fixed_structure_flag(r.u(1)?);
        v.flags.set_motion_vectors_over_pic_boundaries_flag(r.u(1)?);
        v.flags.set_restricted_ref_pic_lists_flag(r.u(1)?);
        v.min_spatial_segmentation_idc = bounded(r, 4095)? as u16;
        v.max_bytes_per_pic_denom = bounded(r, 16)? as u8;
        v.max_bits_per_min_cu_denom = bounded(r, 16)? as u8;
        v.log2_max_mv_length_horizontal = bounded(r, 15)? as u8;
        v.log2_max_mv_length_vertical = bounded(r, 15)? as u8;
    }
    Ok(Vui {
        data: v,
        hrd: timing,
    })
}
