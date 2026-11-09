//! Frame buffers and the per-frame decoding state (AV1 specification
//! sections 5.11 and 7; names follow the specification where practical).
use crate::cdf::Cdfs;

pub const NONE: i8 = -1;

/// One plane of 16-bit samples with a padded allocation.
#[derive(Clone, Default)]
pub struct Plane {
    pub data: Vec<u16>,
    pub stride: usize,
    /// Allocated rows.
    pub rows: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            data: vec![0; width * height],
            stride: width,
            rows: height,
        }
    }
    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> u16 {
        self.data[y * self.stride + x]
    }
    #[inline(always)]
    pub fn set(&mut self, x: usize, y: usize, v: u16) {
        self.data[y * self.stride + x] = v;
    }
}

/// Mode info stored for every 4x4 luma position.
#[derive(Clone, Copy)]
pub struct Mi {
    pub y_mode: u8,
    pub uv_mode: u8,
    pub ref_frame: [i8; 2],
    pub mv: [[i32; 2]; 2],
    pub comp_group_idx: u8,
    pub compound_idx: u8,
    pub interp_filter: [u8; 2],
    pub is_inter: bool,
    pub skip_mode: bool,
    pub skip: bool,
    pub tx_size: u8,
    pub mi_size: u8,
    pub segment_id: u8,
    pub palette_size: [u8; 2],
    pub delta_lf: [i8; 4],
    pub motion_mode: u8,
    pub interintra: bool,
    /// RefFrames was written for this frame (scan point and warp samples).
    pub written: bool,
}

impl Default for Mi {
    fn default() -> Self {
        Self {
            y_mode: 0,
            uv_mode: 0,
            ref_frame: [0, NONE],
            mv: [[0; 2]; 2],
            comp_group_idx: 0,
            compound_idx: 0,
            interp_filter: [0; 2],
            is_inter: false,
            skip_mode: false,
            skip: false,
            tx_size: 0,
            mi_size: 0,
            segment_id: 0,
            palette_size: [0; 2],
            delta_lf: [0; 4],
            motion_mode: 0,
            interintra: false,
            written: false,
        }
    }
}

/// A decoded frame kept for reference and output, with the state that later
/// frames load from it (section 7.20).
pub struct RefFrame {
    pub planes: [Plane; 3],
    pub bit_depth: u8,
    pub sub_x: u8,
    pub sub_y: u8,
    pub num_planes: usize,
    pub upscaled_width: usize,
    pub frame_height: usize,
    pub mi_rows: usize,
    pub mi_cols: usize,
    pub frame_type: u32,
    pub saved_order_hints: [u8; 8],
    pub cdfs: Box<Cdfs>,
    pub mf_ref_frames: Vec<i8>,
    pub mf_mvs: Vec<[i32; 2]>,
    pub segment_ids: Vec<u8>,
    pub header: std::sync::Arc<rpv_av1::header::Header>,
}

/// Loop restoration parameters for one plane.
#[derive(Clone, Default)]
pub struct LrPlane {
    pub unit_rows: usize,
    pub unit_cols: usize,
    pub kind: Vec<u8>,
    pub wiener: Vec<[[i32; 3]; 2]>,
    pub sgr_set: Vec<u8>,
    pub sgr_xqd: Vec<[i32; 2]>,
}
