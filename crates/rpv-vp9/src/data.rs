//! Scalar VP9 native data, without stored pointers.
#![allow(non_snake_case)]
use ash::vk::native::*;
#[derive(Clone, Debug)]
pub struct PictureData {
    pub flags: StdVideoDecodeVP9PictureInfoFlags,
    pub profile: StdVideoVP9Profile,
    pub frame_type: StdVideoVP9FrameType,
    pub frame_context_idx: u8,
    pub reset_frame_context: u8,
    pub refresh_frame_flags: u8,
    pub ref_frame_sign_bias_mask: u8,
    pub interpolation_filter: StdVideoVP9InterpolationFilter,
    pub base_q_idx: u8,
    pub delta_q_y_dc: i8,
    pub delta_q_uv_dc: i8,
    pub delta_q_uv_ac: i8,
    pub tile_cols_log2: u8,
    pub tile_rows_log2: u8,
    pub reserved1: [u16; 3usize],
}
impl Default for PictureData {
    fn default() -> Self {
        Self {
            flags: StdVideoDecodeVP9PictureInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            profile: Default::default(),
            frame_type: Default::default(),
            frame_context_idx: Default::default(),
            reset_frame_context: Default::default(),
            refresh_frame_flags: Default::default(),
            ref_frame_sign_bias_mask: Default::default(),
            interpolation_filter: Default::default(),
            base_q_idx: Default::default(),
            delta_q_y_dc: Default::default(),
            delta_q_uv_dc: Default::default(),
            delta_q_uv_ac: Default::default(),
            tile_cols_log2: Default::default(),
            tile_rows_log2: Default::default(),
            reserved1: Default::default(),
        }
    }
}
impl PictureData {
    pub fn native(&self) -> StdVideoDecodeVP9PictureInfo {
        StdVideoDecodeVP9PictureInfo {
            flags: self.flags,
            profile: self.profile,
            frame_type: self.frame_type,
            frame_context_idx: self.frame_context_idx,
            reset_frame_context: self.reset_frame_context,
            refresh_frame_flags: self.refresh_frame_flags,
            ref_frame_sign_bias_mask: self.ref_frame_sign_bias_mask,
            interpolation_filter: self.interpolation_filter,
            base_q_idx: self.base_q_idx,
            delta_q_y_dc: self.delta_q_y_dc,
            delta_q_uv_dc: self.delta_q_uv_dc,
            delta_q_uv_ac: self.delta_q_uv_ac,
            tile_cols_log2: self.tile_cols_log2,
            tile_rows_log2: self.tile_rows_log2,
            reserved1: self.reserved1,
            pColorConfig: std::ptr::null(),
            pLoopFilter: std::ptr::null(),
            pSegmentation: std::ptr::null(),
        }
    }
}
pub fn color() -> StdVideoVP9ColorConfig {
    StdVideoVP9ColorConfig {
        flags: StdVideoVP9ColorConfigFlags {
            _bitfield_align_1: [],
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        BitDepth: Default::default(),
        subsampling_x: Default::default(),
        subsampling_y: Default::default(),
        reserved1: Default::default(),
        color_space: Default::default(),
    }
}
pub fn filter() -> StdVideoVP9LoopFilter {
    StdVideoVP9LoopFilter {
        flags: StdVideoVP9LoopFilterFlags {
            _bitfield_align_1: [],
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        loop_filter_level: Default::default(),
        loop_filter_sharpness: Default::default(),
        update_ref_delta: Default::default(),
        loop_filter_ref_deltas: Default::default(),
        update_mode_delta: Default::default(),
        loop_filter_mode_deltas: Default::default(),
    }
}
pub fn segmentation() -> StdVideoVP9Segmentation {
    StdVideoVP9Segmentation {
        flags: StdVideoVP9SegmentationFlags {
            _bitfield_align_1: [],
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        segmentation_tree_probs: Default::default(),
        segmentation_pred_prob: Default::default(),
        FeatureEnabled: Default::default(),
        FeatureData: Default::default(),
    }
}
