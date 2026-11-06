//! Owned AV1 scalar data; native pointers only exist inside borrowing callbacks.
#![allow(non_snake_case)]
use ash::vk::native::*;
#[derive(Clone, Debug)]
pub struct SequenceData {
    pub flags: StdVideoAV1SequenceHeaderFlags,
    pub seq_profile: StdVideoAV1Profile,
    pub frame_width_bits_minus_1: u8,
    pub frame_height_bits_minus_1: u8,
    pub max_frame_width_minus_1: u16,
    pub max_frame_height_minus_1: u16,
    pub delta_frame_id_length_minus_2: u8,
    pub additional_frame_id_length_minus_1: u8,
    pub order_hint_bits_minus_1: u8,
    pub seq_force_integer_mv: u8,
    pub seq_force_screen_content_tools: u8,
    pub reserved1: [u8; 5usize],
}
impl Default for SequenceData {
    fn default() -> Self {
        Self {
            flags: StdVideoAV1SequenceHeaderFlags {
                _bitfield_align_1: Default::default(),
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            seq_profile: Default::default(),
            frame_width_bits_minus_1: Default::default(),
            frame_height_bits_minus_1: Default::default(),
            max_frame_width_minus_1: Default::default(),
            max_frame_height_minus_1: Default::default(),
            delta_frame_id_length_minus_2: Default::default(),
            additional_frame_id_length_minus_1: Default::default(),
            order_hint_bits_minus_1: Default::default(),
            seq_force_integer_mv: Default::default(),
            seq_force_screen_content_tools: Default::default(),
            reserved1: Default::default(),
        }
    }
}
impl SequenceData {
    pub fn native(&self) -> StdVideoAV1SequenceHeader {
        StdVideoAV1SequenceHeader {
            flags: self.flags,
            seq_profile: self.seq_profile,
            frame_width_bits_minus_1: self.frame_width_bits_minus_1,
            frame_height_bits_minus_1: self.frame_height_bits_minus_1,
            max_frame_width_minus_1: self.max_frame_width_minus_1,
            max_frame_height_minus_1: self.max_frame_height_minus_1,
            delta_frame_id_length_minus_2: self.delta_frame_id_length_minus_2,
            additional_frame_id_length_minus_1: self.additional_frame_id_length_minus_1,
            order_hint_bits_minus_1: self.order_hint_bits_minus_1,
            seq_force_integer_mv: self.seq_force_integer_mv,
            seq_force_screen_content_tools: self.seq_force_screen_content_tools,
            reserved1: self.reserved1,
            pColorConfig: std::ptr::null(),
            pTimingInfo: std::ptr::null(),
        }
    }
}
#[derive(Clone, Debug)]
pub struct PictureData {
    pub flags: StdVideoDecodeAV1PictureInfoFlags,
    pub frame_type: StdVideoAV1FrameType,
    pub current_frame_id: u32,
    pub OrderHint: u8,
    pub primary_ref_frame: u8,
    pub refresh_frame_flags: u8,
    pub reserved1: u8,
    pub interpolation_filter: StdVideoAV1InterpolationFilter,
    pub TxMode: StdVideoAV1TxMode,
    pub delta_q_res: u8,
    pub delta_lf_res: u8,
    pub SkipModeFrame: [u8; 2usize],
    pub coded_denom: u8,
    pub reserved2: [u8; 3usize],
    pub OrderHints: [u8; 8usize],
    pub expectedFrameId: [u32; 8usize],
}
impl Default for PictureData {
    fn default() -> Self {
        Self {
            flags: StdVideoDecodeAV1PictureInfoFlags {
                _bitfield_align_1: Default::default(),
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            frame_type: Default::default(),
            current_frame_id: Default::default(),
            OrderHint: Default::default(),
            primary_ref_frame: Default::default(),
            refresh_frame_flags: Default::default(),
            reserved1: Default::default(),
            interpolation_filter: Default::default(),
            TxMode: Default::default(),
            delta_q_res: Default::default(),
            delta_lf_res: Default::default(),
            SkipModeFrame: Default::default(),
            coded_denom: Default::default(),
            reserved2: Default::default(),
            OrderHints: Default::default(),
            expectedFrameId: Default::default(),
        }
    }
}
impl PictureData {
    pub fn native(&self) -> StdVideoDecodeAV1PictureInfo {
        StdVideoDecodeAV1PictureInfo {
            flags: self.flags,
            frame_type: self.frame_type,
            current_frame_id: self.current_frame_id,
            OrderHint: self.OrderHint,
            primary_ref_frame: self.primary_ref_frame,
            refresh_frame_flags: self.refresh_frame_flags,
            reserved1: self.reserved1,
            interpolation_filter: self.interpolation_filter,
            TxMode: self.TxMode,
            delta_q_res: self.delta_q_res,
            delta_lf_res: self.delta_lf_res,
            SkipModeFrame: self.SkipModeFrame,
            coded_denom: self.coded_denom,
            reserved2: self.reserved2,
            OrderHints: self.OrderHints,
            expectedFrameId: self.expectedFrameId,
            pTileInfo: std::ptr::null(),
            pQuantization: std::ptr::null(),
            pSegmentation: std::ptr::null(),
            pLoopFilter: std::ptr::null(),
            pCDEF: std::ptr::null(),
            pLoopRestoration: std::ptr::null(),
            pGlobalMotion: std::ptr::null(),
            pFilmGrain: std::ptr::null(),
        }
    }
}
#[derive(Clone, Debug)]
pub struct TileData {
    pub flags: StdVideoAV1TileInfoFlags,
    pub TileCols: u8,
    pub TileRows: u8,
    pub context_update_tile_id: u16,
    pub tile_size_bytes_minus_1: u8,
    pub reserved1: [u8; 7usize],
}
impl Default for TileData {
    fn default() -> Self {
        Self {
            flags: StdVideoAV1TileInfoFlags {
                _bitfield_align_1: Default::default(),
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            TileCols: Default::default(),
            TileRows: Default::default(),
            context_update_tile_id: Default::default(),
            tile_size_bytes_minus_1: Default::default(),
            reserved1: Default::default(),
        }
    }
}
impl TileData {
    pub fn native(&self) -> StdVideoAV1TileInfo {
        StdVideoAV1TileInfo {
            flags: self.flags,
            TileCols: self.TileCols,
            TileRows: self.TileRows,
            context_update_tile_id: self.context_update_tile_id,
            tile_size_bytes_minus_1: self.tile_size_bytes_minus_1,
            reserved1: self.reserved1,
            pMiColStarts: std::ptr::null(),
            pMiRowStarts: std::ptr::null(),
            pWidthInSbsMinus1: std::ptr::null(),
            pHeightInSbsMinus1: std::ptr::null(),
        }
    }
}
pub fn color() -> StdVideoAV1ColorConfig {
    StdVideoAV1ColorConfig {
        flags: StdVideoAV1ColorConfigFlags {
            _bitfield_align_1: Default::default(),
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        BitDepth: Default::default(),
        subsampling_x: Default::default(),
        subsampling_y: Default::default(),
        reserved1: Default::default(),
        color_primaries: Default::default(),
        transfer_characteristics: Default::default(),
        matrix_coefficients: Default::default(),
        chroma_sample_position: Default::default(),
    }
}
pub fn timing() -> StdVideoAV1TimingInfo {
    StdVideoAV1TimingInfo {
        flags: StdVideoAV1TimingInfoFlags {
            _bitfield_align_1: Default::default(),
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        num_units_in_display_tick: Default::default(),
        time_scale: Default::default(),
        num_ticks_per_picture_minus_1: Default::default(),
    }
}
pub fn filter() -> StdVideoAV1LoopFilter {
    StdVideoAV1LoopFilter {
        flags: StdVideoAV1LoopFilterFlags {
            _bitfield_align_1: Default::default(),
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
pub fn quantization() -> StdVideoAV1Quantization {
    StdVideoAV1Quantization {
        flags: StdVideoAV1QuantizationFlags {
            _bitfield_align_1: Default::default(),
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        base_q_idx: Default::default(),
        DeltaQYDc: Default::default(),
        DeltaQUDc: Default::default(),
        DeltaQUAc: Default::default(),
        DeltaQVDc: Default::default(),
        DeltaQVAc: Default::default(),
        qm_y: Default::default(),
        qm_u: Default::default(),
        qm_v: Default::default(),
    }
}
pub fn segmentation() -> StdVideoAV1Segmentation {
    StdVideoAV1Segmentation {
        FeatureEnabled: Default::default(),
        FeatureData: Default::default(),
    }
}
pub fn cdef() -> StdVideoAV1CDEF {
    StdVideoAV1CDEF {
        cdef_damping_minus_3: Default::default(),
        cdef_bits: Default::default(),
        cdef_y_pri_strength: Default::default(),
        cdef_y_sec_strength: Default::default(),
        cdef_uv_pri_strength: Default::default(),
        cdef_uv_sec_strength: Default::default(),
    }
}
pub fn restoration() -> StdVideoAV1LoopRestoration {
    StdVideoAV1LoopRestoration {
        FrameRestorationType: Default::default(),
        LoopRestorationSize: Default::default(),
    }
}
pub fn global_motion() -> StdVideoAV1GlobalMotion {
    StdVideoAV1GlobalMotion {
        GmType: Default::default(),
        gm_params: Default::default(),
    }
}
pub fn grain() -> StdVideoAV1FilmGrain {
    StdVideoAV1FilmGrain {
        flags: StdVideoAV1FilmGrainFlags {
            _bitfield_align_1: Default::default(),
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        grain_scaling_minus_8: Default::default(),
        ar_coeff_lag: Default::default(),
        ar_coeff_shift_minus_6: Default::default(),
        grain_scale_shift: Default::default(),
        grain_seed: Default::default(),
        film_grain_params_ref_idx: Default::default(),
        num_y_points: Default::default(),
        point_y_value: Default::default(),
        point_y_scaling: Default::default(),
        num_cb_points: Default::default(),
        point_cb_value: Default::default(),
        point_cb_scaling: Default::default(),
        num_cr_points: Default::default(),
        point_cr_value: Default::default(),
        point_cr_scaling: Default::default(),
        ar_coeffs_y_plus_128: Default::default(),
        ar_coeffs_cb_plus_128: Default::default(),
        ar_coeffs_cr_plus_128: Default::default(),
        cb_mult: Default::default(),
        cb_luma_mult: Default::default(),
        cb_offset: Default::default(),
        cr_mult: Default::default(),
        cr_luma_mult: Default::default(),
        cr_offset: Default::default(),
    }
}
