//! VP8 frame headers, entropy probabilities and fixed decoding trees.
use crate::bool::BoolDecoder;
use crate::tables as t;
use rpv_core::{Error, Result};

pub(crate) const DC_PRED: u8 = 0;
pub(crate) const V_PRED: u8 = 1;
pub(crate) const H_PRED: u8 = 2;
pub(crate) const TM_PRED: u8 = 3;
pub(crate) const B_PRED: u8 = 4;
pub(crate) const ZEROMV: u8 = 5;
pub(crate) const MV_MODE: u8 = 6;
pub(crate) const SPLITMV: u8 = 7;

pub(crate) const COEFF_BAND: [usize; 16] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7];
pub(crate) const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

pub(crate) const KF_Y_TREE: [i8; 8] = [-4, 2, 4, 6, 0, -1, -2, -3];
pub(crate) const Y_TREE: [i8; 8] = [0, 2, 4, 6, -1, -2, -3, -4];
pub(crate) const UV_TREE: [i8; 6] = [0, 2, -1, 4, -2, -3];
pub(crate) const B_TREE: [i8; 18] = [
    0, 2, -1, 4, -2, 6, 8, 12, -3, 10, -5, -6, -4, 14, -7, 16, -8, -9,
];
pub(crate) const MV_REF_TREE: [i8; 8] = [-5, 2, -6, 4, -7, 6, -8, -9];
pub(crate) const SUBMV_REF_TREE: [i8; 6] = [-10, 2, -11, 4, -12, -13];
pub(crate) const SPLIT_MV_TREE: [i8; 6] = [-3, 2, -2, 4, -0, -1];
pub(crate) const SMALL_MV_TREE: [i8; 14] = [2, 8, 4, 6, 0, -1, -2, -3, 10, 12, -4, -5, -6, -7];

/// Flat coefficient probabilities, indexed as [type][band][context][node].
#[derive(Clone)]
pub(crate) struct Probs {
    pub coeff: [[[[u8; 11]; 3]; 8]; 4],
    pub mv: [[u8; 19]; 2],
    pub y_mode: [u8; 4],
    pub uv_mode: [u8; 3],
    pub intra: u8,
    pub last: u8,
    pub golden: u8,
    pub skip: u8,
    pub skip_enabled: bool,
}

impl Probs {
    pub(crate) fn defaults() -> Self {
        let mut coeff = [[[[0u8; 11]; 3]; 8]; 4];
        for (i, v) in coeff.iter_mut().flatten().flatten().flatten().enumerate() {
            *v = t::COEFF_DEFAULT[i];
        }
        let mut mv = [[0u8; 19]; 2];
        for (i, v) in mv.iter_mut().flatten().enumerate() {
            *v = t::MV_DEFAULT[i];
        }
        let mut y_mode = [0u8; 4];
        y_mode.copy_from_slice(&t::Y_MODE);
        let mut uv_mode = [0u8; 3];
        uv_mode.copy_from_slice(&t::UV_MODE);
        Self {
            coeff,
            mv,
            y_mode,
            uv_mode,
            intra: 0,
            last: 0,
            golden: 0,
            skip: 0,
            skip_enabled: false,
        }
    }

    pub(crate) fn read_updates(&mut self, b: &mut BoolDecoder<'_>, keyframe: bool) {
        let mut i = 0;
        for ty in 0..4 {
            for band in 0..8 {
                for ctx in 0..3 {
                    for node in 0..11 {
                        if b.read(t::COEFF_UPDATE[i]) {
                            self.coeff[ty][band][ctx][node] = b.read_uint(8) as u8;
                        }
                        i += 1;
                    }
                }
            }
        }
        self.skip_enabled = b.read(128);
        if self.skip_enabled {
            self.skip = b.read_uint(8) as u8;
        }
        if keyframe {
            return;
        }
        self.intra = b.read_uint(8) as u8;
        self.last = b.read_uint(8) as u8;
        self.golden = b.read_uint(8) as u8;
        if b.read(128) {
            for v in &mut self.y_mode {
                *v = b.read_uint(8) as u8;
            }
        }
        if b.read(128) {
            for v in &mut self.uv_mode {
                *v = b.read_uint(8) as u8;
            }
        }
        for row in 0..2 {
            for j in 0..19 {
                if b.read(t::MV_UPDATE[row * 19 + j]) {
                    let x = b.read_uint(7) as u8;
                    self.mv[row][j] = if x == 0 { 1 } else { x << 1 };
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub update_data: bool,
    pub absolute: bool,
    pub quant: [i32; 4],
    pub filter: [i32; 4],
    pub tree: [u8; 3],
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct LoopFilter {
    pub simple: bool,
    pub level: u8,
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub ref_delta: [i32; 4],
    pub mode_delta: [i32; 8],
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Quant {
    pub base: u8,
    pub y1_dc: i32,
    pub y2_dc: i32,
    pub y2_ac: i32,
    pub uv_dc: i32,
    pub uv_ac: i32,
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct References {
    pub refresh_golden: bool,
    pub refresh_altref: bool,
    pub copy_golden: u8,
    pub copy_altref: u8,
    pub sign_bias_golden: bool,
    pub sign_bias_altref: bool,
    pub refresh_entropy: bool,
    pub refresh_last: bool,
}

pub(crate) struct FrameHeader<'a> {
    pub keyframe: bool,
    pub profile: u8,
    pub show: bool,
    pub width: u32,
    pub height: u32,
    pub color_space: bool,
    pub full_range: bool,
    pub header: BoolDecoder<'a>,
    pub partitions: usize,
    pub partition_sizes: Vec<usize>,
    pub token_data: &'a [u8],
    pub segmentation: Segmentation,
    pub loop_filter: LoopFilter,
    pub quant: Quant,
    pub references: References,
}

pub(crate) fn parse<'a>(
    data: &'a [u8],
    previous_segmentation: Segmentation,
    previous_filter: LoopFilter,
) -> Result<FrameHeader<'a>> {
    if data.len() < 3 {
        return Err(Error::Invalid("VP8 packet shorter than frame tag".into()));
    }
    let tag = u32::from(data[0]) | (u32::from(data[1]) << 8) | (u32::from(data[2]) << 16);
    let keyframe = tag & 1 == 0;
    let profile = ((tag >> 1) & 7) as u8;
    let show = tag & 0x10 != 0;
    let first_part = ((tag >> 5) & 0x7ffff) as usize;
    if profile > 3 {
        return Err(Error::Unsupported(format!("VP8 profile {profile}")));
    }
    let prefix = if keyframe { 10 } else { 3 };
    if data.len() < prefix || first_part > data.len() - prefix {
        return Err(Error::Invalid("VP8 first partition exceeds packet".into()));
    }
    let mut width = 0;
    let mut height = 0;
    if keyframe {
        if data[3..6] != [0x9d, 0x01, 0x2a] {
            return Err(Error::Invalid("VP8 keyframe start code".into()));
        }
        let raw = u32::from_le_bytes([data[6], data[7], data[8], data[9]]);
        width = raw & 0x3fff;
        height = (raw >> 16) & 0x3fff;
        if width == 0 || height == 0 {
            return Err(Error::Invalid("VP8 keyframe has zero dimension".into()));
        }
    }
    let part0 = &data[prefix..prefix + first_part];
    let mut header = BoolDecoder::new(part0)?;

    let mut segmentation = if keyframe {
        Segmentation {
            tree: [255; 3],
            ..Segmentation::default()
        }
    } else {
        previous_segmentation
    };
    let mut color_space = false;
    let mut full_range = false;
    if keyframe {
        color_space = header.read(128);
        full_range = header.read(128);
    }
    segmentation.enabled = header.read(128);
    if segmentation.enabled {
        segmentation.update_map = header.read(128);
        segmentation.update_data = header.read(128);
        if segmentation.update_data {
            segmentation.absolute = header.read(128);
            for i in 0..4 {
                segmentation.quant[i] = header.maybe_int(7);
            }
            for i in 0..4 {
                segmentation.filter[i] = header.maybe_int(6);
            }
        }
        if segmentation.update_map {
            for i in 0..3 {
                segmentation.tree[i] = if header.read(128) {
                    header.read_uint(8) as u8
                } else {
                    255
                };
            }
        }
    } else {
        segmentation.update_map = false;
    }

    let mut loop_filter = if keyframe {
        LoopFilter::default()
    } else {
        previous_filter
    };
    loop_filter.simple = header.read(128);
    loop_filter.level = header.read_uint(6) as u8;
    loop_filter.sharpness = header.read_uint(3) as u8;
    loop_filter.delta_enabled = header.read(128);
    if loop_filter.delta_enabled && header.read(128) {
        for i in 0..4 {
            loop_filter.ref_delta[i] = header.maybe_int(6);
        }
        for i in 0..4 {
            loop_filter.mode_delta[4 + i] = header.maybe_int(6);
        }
    }

    let partitions = 1usize << header.read_uint(2);
    let suffix = &data[prefix + first_part..];
    let table_len = 3 * (partitions - 1);
    if suffix.len() < table_len {
        return Err(Error::Invalid("VP8 partition size table truncated".into()));
    }
    let mut remaining = suffix.len() - table_len;
    let mut partition_sizes = Vec::with_capacity(partitions);
    for i in 0..partitions {
        let size = if i + 1 < partitions {
            let at = 3 * i;
            usize::from(suffix[at])
                | (usize::from(suffix[at + 1]) << 8)
                | (usize::from(suffix[at + 2]) << 16)
        } else {
            remaining
        };
        if size > remaining {
            return Err(Error::Invalid("VP8 token partition exceeds packet".into()));
        }
        remaining -= size;
        partition_sizes.push(size);
    }
    let token_data = &suffix[table_len..];

    let quant = Quant {
        base: header.read_uint(7) as u8,
        y1_dc: header.maybe_int(4),
        y2_dc: header.maybe_int(4),
        y2_ac: header.maybe_int(4),
        uv_dc: header.maybe_int(4),
        uv_ac: header.maybe_int(4),
    };

    let mut references = References::default();
    if keyframe {
        references.refresh_golden = true;
        references.refresh_altref = true;
        references.refresh_last = true;
        references.refresh_entropy = header.read(128);
    } else {
        references.refresh_golden = header.read(128);
        references.refresh_altref = header.read(128);
        if !references.refresh_golden {
            references.copy_golden = header.read_uint(2) as u8;
        }
        if !references.refresh_altref {
            references.copy_altref = header.read_uint(2) as u8;
        }
        references.sign_bias_golden = header.read(128);
        references.sign_bias_altref = header.read(128);
        references.refresh_entropy = header.read(128);
        references.refresh_last = header.read(128);
    }

    Ok(FrameHeader {
        keyframe,
        profile,
        show,
        width,
        height,
        color_space,
        full_range,
        header,
        partitions,
        partition_sizes,
        token_data,
        segmentation,
        loop_filter,
        quant,
        references,
    })
}
