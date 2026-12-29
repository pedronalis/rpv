//! Bounded H.264 7.3 syntax readers. Payload bytes are never unescaped for decode.
use ash::vk::native as stdv;
use rpv_core::{
    ColorInfo, Error, Result,
    bits::{BitReader, unescape},
};

pub(crate) fn invalid(s: &str) -> Error {
    Error::Invalid(s.into())
}
fn ue(r: &mut BitReader<'_>, max: u32) -> Result<u32> {
    let v = r.ue()?;
    if v > max {
        return Err(invalid("Exp-Golomb field out of range"));
    }
    Ok(v)
}
fn se(r: &mut BitReader<'_>, min: i32, max: i32) -> Result<i32> {
    let v = r.se()?;
    if v < min || v > max {
        return Err(invalid("signed field out of range"));
    }
    Ok(v)
}
fn flag(r: &mut BitReader<'_>) -> Result<u32> {
    r.u(1)
}

#[derive(Clone, Debug)]
pub struct Sps {
    pub profile: u32,
    pub constraints: u8,
    pub level: u8,
    pub id: u8,
    pub chroma: u32,
    pub separate_plane: bool,
    pub depth_luma: u8,
    pub depth_chroma: u8,
    pub qp_bypass: bool,
    pub scaling_present: bool,
    pub scaling: stdv::StdVideoH264ScalingLists,
    pub log2_frame_num: u8,
    pub poc_type: u32,
    pub log2_poc: u8,
    pub delta_always_zero: bool,
    pub offset_non_ref: i32,
    pub offset_top_bottom: i32,
    pub offsets: Vec<i32>,
    pub max_refs: u8,
    pub gaps_allowed: bool,
    pub width_mbs: u32,
    pub height_map_units: u32,
    pub frame_only: bool,
    pub mbaff: bool,
    pub direct_8x8: bool,
    pub crop: [u32; 4],
    pub width: u32,
    pub height: u32,
    pub vui: Option<Vui>,
}
#[derive(Clone, Debug)]
pub struct Vui {
    pub aspect: u32,
    pub sar: [u16; 2],
    pub overscan: Option<bool>,
    pub video_format: u8,
    pub video_signal: bool,
    pub color: ColorInfo,
    pub colour_description: bool,
    pub chroma_loc: Option<[u8; 2]>,
    pub timing: Option<(u32, u32, bool)>,
    pub nal_hrd: Option<stdv::StdVideoH264HrdParameters>,
    pub vcl_hrd: Option<stdv::StdVideoH264HrdParameters>,
    pub low_delay_hrd: bool,
    pub pic_struct: bool,
    pub restriction: bool,
    pub motion_over_boundaries: bool,
    pub reorder: u8,
    pub max_dpb: u8,
}
#[derive(Clone, Debug)]
pub struct Pps {
    pub id: u8,
    pub sps_id: u8,
    pub entropy: bool,
    pub bottom_poc: bool,
    pub groups: u8,
    pub map_type: u32,
    pub change_rate: u32,
    pub group_data: Vec<u32>,
    pub default_refs: [u8; 2],
    pub weighted: bool,
    pub weighted_bipred: u32,
    pub init_qp: i8,
    pub init_qs: i8,
    pub chroma_qp: i8,
    pub second_chroma_qp: i8,
    pub deblock: bool,
    pub constrained_intra: bool,
    pub redundant: bool,
    pub transform8: bool,
    pub scaling_present: bool,
    pub scaling: stdv::StdVideoH264ScalingLists,
}

const DEFAULT_4_INTRA: [u8; 16] = [
    6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42,
];
const DEFAULT_4_INTER: [u8; 16] = [
    10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34,
];
const DEFAULT_8_INTRA: [u8; 64] = [
    6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23, 23, 23, 23, 23, 23, 25, 25, 25,
    25, 25, 25, 25, 27, 27, 27, 27, 27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31,
    31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42,
];
const DEFAULT_8_INTER: [u8; 64] = [
    9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21, 21, 21, 21, 21, 21, 22, 22, 22,
    22, 22, 22, 22, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27,
    27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35,
];
fn flat_scaling() -> stdv::StdVideoH264ScalingLists {
    stdv::StdVideoH264ScalingLists {
        scaling_list_present_mask: 0,
        use_default_scaling_matrix_mask: 0,
        ScalingList4x4: [[16; 16]; 6],
        ScalingList8x8: [[16; 64]; 6],
    }
}
fn scaling_list(r: &mut BitReader<'_>, list: &mut [u8]) -> Result<bool> {
    let (mut last, mut next) = (8i32, 8i32);
    let mut default = false;
    for (i, value) in list.iter_mut().enumerate() {
        if next != 0 {
            next = (last + se(r, -128, 127)?).rem_euclid(256);
            default |= i == 0 && next == 0;
        }
        *value = if next == 0 { last } else { next } as u8;
        last = *value as i32;
    }
    Ok(default)
}
fn scaling(
    r: &mut BitReader<'_>,
    count: usize,
    fallback: Option<&stdv::StdVideoH264ScalingLists>,
) -> Result<stdv::StdVideoH264ScalingLists> {
    let mut lists = flat_scaling();
    for i in 0..count {
        let present = r.flag()?;
        let default = if present {
            lists.scaling_list_present_mask |= 1 << i;
            if i < 6 {
                scaling_list(r, &mut lists.ScalingList4x4[i])?
            } else {
                scaling_list(r, &mut lists.ScalingList8x8[i - 6])?
            }
        } else {
            false
        };
        if default {
            lists.use_default_scaling_matrix_mask |= 1 << i;
        }
        if !present || default {
            if i < 6 {
                lists.ScalingList4x4[i] = if default || (fallback.is_none() && (i == 0 || i == 3)) {
                    if i < 3 {
                        DEFAULT_4_INTRA
                    } else {
                        DEFAULT_4_INTER
                    }
                } else if i == 0 || i == 3 {
                    fallback.unwrap().ScalingList4x4[i]
                } else {
                    lists.ScalingList4x4[i - 1]
                };
            } else {
                lists.ScalingList8x8[i - 6] = if default || (fallback.is_none() && i < 8) {
                    if i % 2 == 0 {
                        DEFAULT_8_INTRA
                    } else {
                        DEFAULT_8_INTER
                    }
                } else if i < 8 {
                    fallback.unwrap().ScalingList8x8[i - 6]
                } else {
                    lists.ScalingList8x8[i - 8]
                };
            }
        }
    }
    Ok(lists)
}

pub fn parse_sps(nal: &[u8]) -> Result<Sps> {
    if nal.first().copied().unwrap_or(0) & 0x9f != 7 {
        return Err(invalid("not an SPS NAL"));
    }
    let rbsp = unescape(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile = r.u(8)?;
    let constraints = r.u(8)? as u8;
    if constraints & 3 != 0 {
        return Err(invalid("reserved SPS bits"));
    }
    let level = r.u(8)? as u8;
    let id = ue(&mut r, 31)? as u8;
    let mut s = Sps {
        profile,
        constraints,
        level,
        id,
        chroma: 1,
        separate_plane: false,
        depth_luma: 8,
        depth_chroma: 8,
        qp_bypass: false,
        scaling_present: false,
        scaling: flat_scaling(),
        log2_frame_num: 4,
        poc_type: 0,
        log2_poc: 4,
        delta_always_zero: false,
        offset_non_ref: 0,
        offset_top_bottom: 0,
        offsets: Vec::new(),
        max_refs: 0,
        gaps_allowed: false,
        width_mbs: 0,
        height_map_units: 0,
        frame_only: true,
        mbaff: false,
        direct_8x8: false,
        crop: [0; 4],
        width: 0,
        height: 0,
        vui: None,
    };
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        s.chroma = ue(&mut r, 3)?;
        if s.chroma == 3 {
            s.separate_plane = r.flag()?;
        }
        s.depth_luma = ue(&mut r, 6)? as u8 + 8;
        s.depth_chroma = ue(&mut r, 6)? as u8 + 8;
        s.qp_bypass = r.flag()?;
        s.scaling_present = r.flag()?;
        if s.scaling_present {
            s.scaling = scaling(&mut r, if s.chroma == 3 { 12 } else { 8 }, None)?;
        }
    }
    s.log2_frame_num = ue(&mut r, 12)? as u8 + 4;
    s.poc_type = ue(&mut r, 2)?;
    if s.poc_type == 0 {
        s.log2_poc = ue(&mut r, 12)? as u8 + 4;
    }
    if s.poc_type == 1 {
        s.delta_always_zero = r.flag()?;
        s.offset_non_ref = r.se()?;
        s.offset_top_bottom = r.se()?;
        let n = ue(&mut r, 255)?;
        for _ in 0..n {
            s.offsets.push(r.se()?);
        }
    }
    s.max_refs = ue(&mut r, 16)? as u8;
    s.gaps_allowed = r.flag()?;
    s.width_mbs = ue(&mut r, 65535)? + 1;
    s.height_map_units = ue(&mut r, 65535)? + 1;
    if s.width_mbs as u64 * s.height_map_units as u64 > 1 << 20 {
        return Err(invalid("SPS picture size exceeds limit"));
    }
    s.frame_only = r.flag()?;
    if !s.frame_only {
        s.mbaff = r.flag()?;
    }
    s.direct_8x8 = r.flag()?;
    if r.flag()? {
        for v in &mut s.crop {
            *v = ue(&mut r, 1 << 20)?;
        }
    }
    let chroma_array = if s.separate_plane { 0 } else { s.chroma };
    let crop_x = if chroma_array == 1 || chroma_array == 2 {
        2
    } else {
        1
    };
    let crop_y = (if chroma_array == 1 { 2 } else { 1 }) * if s.frame_only { 1 } else { 2 };
    s.width = (s.width_mbs * 16)
        .checked_sub((s.crop[0] + s.crop[1]) * crop_x)
        .filter(|&w| w > 0)
        .ok_or_else(|| invalid("invalid SPS crop width"))?;
    s.height = (s.height_map_units * 16 * if s.frame_only { 1 } else { 2 })
        .checked_sub((s.crop[2] + s.crop[3]) * crop_y)
        .filter(|&h| h > 0)
        .ok_or_else(|| invalid("invalid SPS crop height"))?;
    if r.flag()? {
        s.vui = Some(parse_vui(&mut r, s.max_refs)?);
    }
    trailing(&mut r)?;
    Ok(s)
}
fn trailing(r: &mut BitReader<'_>) -> Result<()> {
    if !r.flag()? {
        return Err(invalid("missing RBSP stop bit"));
    }
    while r.bits_left() > 0 {
        if r.u(r.bits_left().min(32) as u32)? != 0 {
            return Err(invalid("nonzero RBSP padding"));
        }
    }
    Ok(())
}
fn more(r: &BitReader<'_>, rbsp: &[u8]) -> bool {
    let mut rest = BitReader::new(&rbsp[r.position() / 8..]);
    let _ = rest.u((r.position() % 8) as u32);
    if !rest.flag().unwrap_or(false) {
        return true;
    }
    while rest.bits_left() > 0 {
        if rest.u(rest.bits_left().min(32) as u32).unwrap_or(1) != 0 {
            return true;
        }
    }
    false
}
fn parse_hrd(r: &mut BitReader<'_>) -> Result<stdv::StdVideoH264HrdParameters> {
    let mut h = stdv::StdVideoH264HrdParameters {
        cpb_cnt_minus1: ue(r, 31)? as u8,
        bit_rate_scale: r.u(4)? as u8,
        cpb_size_scale: r.u(4)? as u8,
        reserved1: 0,
        bit_rate_value_minus1: [0; 32],
        cpb_size_value_minus1: [0; 32],
        cbr_flag: [0; 32],
        initial_cpb_removal_delay_length_minus1: 0,
        cpb_removal_delay_length_minus1: 0,
        dpb_output_delay_length_minus1: 0,
        time_offset_length: 0,
    };
    for i in 0..=h.cpb_cnt_minus1 as usize {
        h.bit_rate_value_minus1[i] = r.ue()?;
        h.cpb_size_value_minus1[i] = r.ue()?;
        h.cbr_flag[i] = flag(r)? as u8;
    }
    h.initial_cpb_removal_delay_length_minus1 = r.u(5)?;
    h.cpb_removal_delay_length_minus1 = r.u(5)?;
    h.dpb_output_delay_length_minus1 = r.u(5)?;
    h.time_offset_length = r.u(5)?;
    Ok(h)
}
fn parse_vui(r: &mut BitReader<'_>, max_refs: u8) -> Result<Vui> {
    let mut v = Vui {
        aspect: 0,
        sar: [0; 2],
        overscan: None,
        video_format: 5,
        video_signal: false,
        color: ColorInfo {
            matrix: 2,
            primaries: 2,
            transfer: 2,
            full_range: false,
        },
        colour_description: false,
        chroma_loc: None,
        timing: None,
        nal_hrd: None,
        vcl_hrd: None,
        low_delay_hrd: false,
        pic_struct: false,
        restriction: false,
        motion_over_boundaries: true,
        reorder: 16,
        max_dpb: 16,
    };
    if r.flag()? {
        v.aspect = r.u(8)?;
        if v.aspect == 255 {
            v.sar = [r.u(16)? as u16, r.u(16)? as u16];
        }
    }
    if r.flag()? {
        v.overscan = Some(r.flag()?);
    }
    v.video_signal = r.flag()?;
    if v.video_signal {
        v.video_format = r.u(3)? as u8;
        v.color.full_range = r.flag()?;
        v.colour_description = r.flag()?;
        if v.colour_description {
            v.color.primaries = r.u(8)? as u8;
            v.color.transfer = r.u(8)? as u8;
            v.color.matrix = r.u(8)? as u8;
        }
    }
    if r.flag()? {
        v.chroma_loc = Some([ue(r, 5)? as u8, ue(r, 5)? as u8]);
    }
    if r.flag()? {
        let tick = r.u(32)?;
        let scale = r.u(32)?;
        let fixed = r.flag()?;
        if tick == 0 || scale == 0 {
            return Err(invalid("zero SPS clock"));
        }
        v.timing = Some((tick, scale, fixed));
    }
    if r.flag()? {
        v.nal_hrd = Some(parse_hrd(r)?);
    }
    if r.flag()? {
        v.vcl_hrd = Some(parse_hrd(r)?);
    }
    if v.nal_hrd.is_some() || v.vcl_hrd.is_some() {
        v.low_delay_hrd = r.flag()?;
    }
    v.pic_struct = r.flag()?;
    v.restriction = r.flag()?;
    if v.restriction {
        v.motion_over_boundaries = r.flag()?;
        for max in [16, 16, 16, 16] {
            ue(r, max)?;
        }
        v.reorder = ue(r, 16)? as u8;
        v.max_dpb = ue(r, 16)? as u8;
        if v.reorder > v.max_dpb || v.max_dpb < max_refs {
            return Err(invalid("SPS DPB restriction"));
        }
    }
    Ok(v)
}

pub fn pps_ids(nal: &[u8]) -> Result<(u8, u8)> {
    if nal.first().copied().unwrap_or(0) & 0x9f != 8 {
        return Err(invalid("not a PPS NAL"));
    }
    let data = unescape(&nal[1..]);
    let mut r = BitReader::new(&data);
    Ok((ue(&mut r, 255)? as u8, ue(&mut r, 31)? as u8))
}
pub fn parse_pps(nal: &[u8], sps: &Sps) -> Result<Pps> {
    let (id, sps_id) = pps_ids(nal)?;
    if sps_id != sps.id {
        return Err(invalid("PPS points to another SPS"));
    }
    let rbsp = unescape(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    r.ue()?;
    r.ue()?;
    let mut p = Pps {
        id,
        sps_id,
        entropy: r.flag()?,
        bottom_poc: r.flag()?,
        groups: ue(&mut r, 7)? as u8 + 1,
        map_type: 0,
        change_rate: 1,
        group_data: Vec::new(),
        default_refs: [0; 2],
        weighted: false,
        weighted_bipred: 0,
        init_qp: 0,
        init_qs: 0,
        chroma_qp: 0,
        second_chroma_qp: 0,
        deblock: false,
        constrained_intra: false,
        redundant: false,
        transform8: false,
        scaling_present: false,
        scaling: sps.scaling,
    };
    if p.groups > 1 {
        p.map_type = ue(&mut r, 6)?;
        let n = match p.map_type {
            0 => p.groups as u32,
            2 => 2 * (p.groups as u32 - 1),
            _ => 0,
        };
        for _ in 0..n {
            p.group_data.push(ue(&mut r, 1 << 20)?);
        }
        if (3..=5).contains(&p.map_type) {
            p.group_data.push(flag(&mut r)?);
            p.change_rate = ue(&mut r, 1 << 20)? + 1;
        }
        if p.map_type == 6 {
            let n = ue(&mut r, 1 << 20)? + 1;
            let bits = 32 - (p.groups as u32 - 1).leading_zeros();
            for _ in 0..n {
                let group = r.u(bits)?;
                if group >= p.groups as u32 {
                    return Err(invalid("invalid slice group"));
                }
                p.group_data.push(group);
            }
        }
    }
    p.default_refs = [ue(&mut r, 31)? as u8 + 1, ue(&mut r, 31)? as u8 + 1];
    p.weighted = r.flag()?;
    p.weighted_bipred = r.u(2)?;
    if p.weighted_bipred > 2 {
        return Err(invalid("reserved weighted biprediction mode"));
    }
    p.init_qp = se(&mut r, -26 - 6 * (sps.depth_luma as i32 - 8), 25)? as i8;
    p.init_qs = se(&mut r, -26, 25)? as i8;
    p.chroma_qp = se(&mut r, -12, 12)? as i8;
    p.deblock = r.flag()?;
    p.constrained_intra = r.flag()?;
    p.redundant = r.flag()?;
    p.second_chroma_qp = p.chroma_qp;
    if more(&r, &rbsp) {
        p.transform8 = r.flag()?;
        p.scaling_present = r.flag()?;
        if p.scaling_present {
            p.scaling = scaling(
                &mut r,
                6 + if p.transform8 {
                    if sps.chroma == 3 { 6 } else { 2 }
                } else {
                    0
                },
                // Clause 7.4.2.2: absent PPS lists fall back to the SPS
                // lists (rule B) only when the SPS carries a matrix;
                // otherwise rule A applies, with the default lists.
                sps.scaling_present.then_some(&sps.scaling),
            )?;
        }
        p.second_chroma_qp = se(&mut r, -12, 12)? as i8;
    }
    trailing(&mut r)?;
    Ok(p)
}

#[derive(Clone, Debug)]
/// `pred_weight_table` (clause 7.3.3.2) of one slice: explicit weighted
/// prediction weights and offsets per reference index and list, with the
/// inferred defaults (weight `1 << log2_denom`, offset 0) already applied.
pub struct PredWeights {
    pub luma_log2: u8,
    pub chroma_log2: u8,
    /// `luma_weight/offset_lX[i]` per list and reference index.
    pub luma: [[(i32, i32); 32]; 2],
    /// `chroma_weight/offset_lX[i][j]` per list, reference index and Cb/Cr.
    pub chroma: [[[(i32, i32); 2]; 32]; 2],
}

impl PredWeights {
    fn new(luma_log2: u8, chroma_log2: u8) -> Self {
        let luma = [[(1 << luma_log2, 0); 32]; 2];
        let chroma = [[[(1 << chroma_log2, 0); 2]; 32]; 2];
        Self {
            luma_log2,
            chroma_log2,
            luma,
            chroma,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Slice {
    pub first_mb: u32,
    pub kind: u32,
    pub pps_id: u8,
    pub frame_num: u16,
    pub field: bool,
    pub bottom: bool,
    pub idr: bool,
    pub idr_id: u16,
    pub reference: bool,
    pub poc_lsb: u32,
    pub delta_bottom: i32,
    pub delta: [i32; 2],
    pub no_prior_output: bool,
    pub long_term: bool,
    pub adaptive: bool,
    pub mmco: Vec<(u32, u32, u32)>,
    pub modifications: [Vec<(u32, u32)>; 2],
    pub active_refs: [u8; 2],
    /// `direct_spatial_mv_pred_flag` of B slices (clause 7.4.3).
    pub direct_spatial: bool,
    /// `cabac_init_idc` of CABAC inter slices (clause 7.4.3); 0 for I
    /// slices, CAVLC slices and when the syntax element is absent.
    pub init_idc: u8,
    /// The prediction weight table, present when the slice carries one.
    pub weights: Option<Box<PredWeights>>,
    /// `slice_qp_delta`; `SliceQPY` is `26 + pic_init_qp_minus26 + qp_delta`.
    pub qp_delta: i32,
    /// `disable_deblocking_filter_idc`; 0 when the PPS has no filter control.
    pub disable_deblock: u8,
    /// `slice_alpha_c0_offset` / `slice_beta_offset`; absent means 0.
    pub alpha_offset: i8,
    pub beta_offset: i8,
    /// Bit position after the slice header inside the unescaped NAL payload.
    pub header_bits: usize,
}
pub fn slice_pps_id(nal: &[u8]) -> Result<u8> {
    if nal.is_empty() {
        return Err(invalid("empty slice"));
    }
    // Three Exp-Golomb codes: never the whole slice.
    let data = unescape(&nal[1..nal.len().min(1 + 64)]);
    let mut r = BitReader::new(&data);
    r.ue()?;
    ue(&mut r, 9)?;
    Ok(ue(&mut r, 255)? as u8)
}
/// Payload bytes the header is first read from.
const HEAD: usize = 1024;

pub fn parse_slice(nal: &[u8], sps: &Sps, pps: &Pps) -> Result<Slice> {
    parse_head(nal, sps, pps, HEAD)
}

/// Reads the header from the first `head` payload bytes, and from the whole payload when that
/// fails, so every error and every longer header comes from the complete slice.
fn parse_head(nal: &[u8], sps: &Sps, pps: &Pps, head: usize) -> Result<Slice> {
    if nal.len().saturating_sub(1) > head
        && let Ok(slice) = parse_payload(nal, &nal[1..1 + head], sps, pps)
    {
        return Ok(slice);
    }
    parse_payload(nal, nal.get(1..).unwrap_or(&[]), sps, pps)
}

fn parse_payload(nal: &[u8], payload: &[u8], sps: &Sps, pps: &Pps) -> Result<Slice> {
    let header = *nal.first().ok_or_else(|| invalid("empty slice"))?;
    if ![1, 2, 5].contains(&(header & 31)) || header & 0x80 != 0 {
        return Err(invalid("unsupported slice NAL"));
    }
    let data = unescape(payload);
    let mut r = BitReader::new(&data);
    let first_mb = ue(&mut r, sps.width_mbs * sps.height_map_units * 2 - 1)?;
    let kind = ue(&mut r, 9)? % 5;
    let pps_id = ue(&mut r, 255)? as u8;
    if pps_id != pps.id {
        return Err(invalid("slice PPS mismatch"));
    }
    if sps.separate_plane {
        r.u(2)?;
    }
    let frame_num = r.u(sps.log2_frame_num as u32)? as u16;
    let field = if !sps.frame_only { r.flag()? } else { false };
    let bottom = if field { r.flag()? } else { false };
    let idr = header & 31 == 5;
    if idr && (header & 0x60 == 0 || frame_num != 0 || (kind != 2 && kind != 4)) {
        return Err(invalid(
            "IDR must be an intra reference with frame_num zero",
        ));
    }
    let mut s = Slice {
        first_mb,
        kind,
        pps_id,
        frame_num,
        field,
        bottom,
        idr,
        idr_id: if idr { ue(&mut r, 65535)? as u16 } else { 0 },
        reference: header & 0x60 != 0,
        poc_lsb: 0,
        delta_bottom: 0,
        delta: [0; 2],
        no_prior_output: false,
        long_term: false,
        adaptive: false,
        mmco: Vec::new(),
        modifications: [Vec::new(), Vec::new()],
        active_refs: [1; 2],
        direct_spatial: false,
        init_idc: 0,
        weights: None,
        qp_delta: 0,
        disable_deblock: 0,
        alpha_offset: 0,
        beta_offset: 0,
        header_bits: 0,
    };
    if sps.poc_type == 0 {
        s.poc_lsb = r.u(sps.log2_poc as u32)?;
        if pps.bottom_poc && !field {
            s.delta_bottom = r.se()?;
        }
    }
    if sps.poc_type == 1 && !sps.delta_always_zero {
        s.delta[0] = r.se()?;
        if pps.bottom_poc && !field {
            s.delta[1] = r.se()?;
        }
    }
    if pps.redundant {
        ue(&mut r, 127)?;
    }
    if kind == 1 {
        s.direct_spatial = r.flag()?;
    }
    let mut refs = pps.default_refs;
    if [0, 1, 3].contains(&kind) && r.flag()? {
        refs[0] = ue(&mut r, 31)? as u8 + 1;
        if kind == 1 {
            refs[1] = ue(&mut r, 31)? as u8 + 1;
        }
    }
    s.active_refs = refs;
    for list in 0..if kind == 1 {
        2
    } else if kind != 2 && kind != 4 {
        1
    } else {
        0
    } {
        if r.flag()? {
            for n in 0..=64 {
                if n == 64 {
                    return Err(invalid("unbounded reference list modification"));
                }
                let op = ue(&mut r, 3)?;
                if op == 3 {
                    break;
                }
                let max_arg = if matches!(op, 0 | 1) {
                    (1u32 << (sps.log2_frame_num + u8::from(s.field))) - 1
                } else {
                    65535
                };
                let arg = ue(&mut r, max_arg)?;
                s.modifications[list].push((op, arg));
            }
        }
    }
    if (pps.weighted && (kind == 0 || kind == 3)) || (pps.weighted_bipred == 1 && kind == 1) {
        let luma_log2 = ue(&mut r, 7)? as u8;
        let chroma = sps.chroma != 0 && !sps.separate_plane;
        let chroma_log2 = if chroma { ue(&mut r, 7)? as u8 } else { 0 };
        let mut table = PredWeights::new(luma_log2, chroma_log2);
        for (list, &n) in refs.iter().enumerate().take(if kind == 1 { 2 } else { 1 }) {
            for i in 0..n as usize {
                if r.flag()? {
                    table.luma[list][i] = (se(&mut r, -128, 127)?, se(&mut r, -128, 127)?);
                }
                if chroma && r.flag()? {
                    for slot in table.chroma[list][i].iter_mut() {
                        *slot = (se(&mut r, -128, 127)?, se(&mut r, -128, 127)?);
                    }
                }
            }
        }
        s.weights = Some(Box::new(table));
    }
    if s.reference {
        if idr {
            s.no_prior_output = r.flag()?;
            s.long_term = r.flag()?;
        } else {
            s.adaptive = r.flag()?;
            if s.adaptive {
                for n in 0..=64 {
                    if n == 64 {
                        return Err(invalid("unbounded MMCO"));
                    }
                    let op = ue(&mut r, 6)?;
                    if op == 0 {
                        break;
                    }
                    let max_a = if matches!(op, 1 | 3) {
                        (1u32 << (sps.log2_frame_num + u8::from(s.field))) - 1
                    } else {
                        65535
                    };
                    let a = if [1, 2, 3, 4, 6].contains(&op) {
                        ue(&mut r, max_a)?
                    } else {
                        0
                    };
                    let b = if op == 3 { ue(&mut r, 31)? } else { 0 };
                    if (op == 4 && a > 32) || (op == 6 && a > 31) {
                        return Err(invalid("long term frame index"));
                    }
                    s.mmco.push((op, a, b));
                }
            }
        }
    }
    if pps.entropy && kind != 2 && kind != 4 {
        s.init_idc = ue(&mut r, 2)? as u8;
    }
    s.qp_delta = se(&mut r, -87, 77)?;
    if kind == 3 || kind == 4 {
        if kind == 3 {
            r.flag()?;
        }
        se(&mut r, -51, 51)?;
    }
    if pps.deblock {
        let disable = ue(&mut r, 2)?;
        s.disable_deblock = disable as u8;
        if disable != 1 {
            s.alpha_offset = se(&mut r, -6, 6)? as i8;
            s.beta_offset = se(&mut r, -6, 6)? as i8;
        }
    }
    if pps.groups > 1 && (3..=5).contains(&pps.map_type) {
        let units = sps.width_mbs * sps.height_map_units;
        let values = units.div_ceil(pps.change_rate) + 1;
        r.u(32 - (values - 1).leading_zeros())?;
    }
    s.header_bits = r.position();
    Ok(s)
}

#[derive(Clone, Default)]
pub struct Poc {
    prev_msb: i64,
    prev_lsb: i64,
    prev_frame_num: i64,
    frame_num_offset: i64,
}
impl Poc {
    pub fn compute(&mut self, sps: &Sps, s: &Slice) -> Result<[i32; 2]> {
        let (_raw, stored, _offset) = self.compute_with_mmco5(sps, s)?;
        Ok(stored)
    }
    /// Returns `(raw_poc, stored_poc, mmco5_offset)`. For non-MMCO5 pictures
    /// `raw_poc == stored_poc` and `mmco5_offset == 0`.
    pub fn compute_with_mmco5(
        &mut self,
        sps: &Sps,
        s: &Slice,
    ) -> Result<([i32; 2], [i32; 2], i32)> {
        if s.idr {
            *self = Self::default();
        }
        if !s.idr && self.prev_frame_num > s.frame_num as i64 {
            self.frame_num_offset += 1i64 << sps.log2_frame_num;
        }
        let mut fields = [0i64; 2];
        match sps.poc_type {
            0 => {
                let max = 1i64 << sps.log2_poc;
                let lsb = s.poc_lsb as i64;
                let msb = if lsb < self.prev_lsb && self.prev_lsb - lsb >= max / 2 {
                    self.prev_msb + max
                } else if lsb > self.prev_lsb && lsb - self.prev_lsb > max / 2 {
                    self.prev_msb - max
                } else {
                    self.prev_msb
                };
                fields = [
                    msb + lsb,
                    msb + lsb + if s.field { 0 } else { s.delta_bottom as i64 },
                ];
                if s.reference {
                    self.prev_msb = msb;
                    self.prev_lsb = lsb;
                }
            }
            1 => {
                let mut abs = if sps.offsets.is_empty() {
                    0
                } else {
                    self.frame_num_offset + s.frame_num as i64
                };
                if !s.reference && abs > 0 {
                    abs -= 1;
                }
                let mut expected = 0i64;
                if abs > 0 {
                    let n = sps.offsets.len() as i64;
                    expected = (abs - 1) / n * sps.offsets.iter().map(|&v| v as i64).sum::<i64>();
                    for &v in &sps.offsets[..=((abs - 1) % n) as usize] {
                        expected += v as i64;
                    }
                }
                if !s.reference {
                    expected += sps.offset_non_ref as i64;
                }
                fields[0] = expected + s.delta[0] as i64;
                fields[1] = fields[0]
                    + sps.offset_top_bottom as i64
                    + if s.field { 0 } else { s.delta[1] as i64 };
            }
            2 => {
                let val = if s.idr {
                    0
                } else {
                    2 * (self.frame_num_offset + s.frame_num as i64) - i64::from(!s.reference)
                };
                fields = [val, val];
            }
            _ => return Err(invalid("invalid POC type")),
        }
        self.prev_frame_num = s.frame_num as i64;
        let raw = [
            i32::try_from(fields[0]).map_err(|_| invalid("POC overflow"))?,
            i32::try_from(fields[1]).map_err(|_| invalid("POC overflow"))?,
        ];
        let mut mmco5_offset = 0i32;
        if s.mmco.iter().any(|m| m.0 == 5) {
            let offset = if s.field {
                fields[usize::from(s.bottom)]
            } else {
                fields[0].min(fields[1])
            };
            mmco5_offset = i32::try_from(offset).map_err(|_| invalid("POC overflow"))?;
            fields[0] -= offset;
            fields[1] -= offset;
            self.prev_frame_num = 0;
            self.frame_num_offset = 0;
            self.prev_msb = 0;
            self.prev_lsb = if s.field && s.bottom { 0 } else { fields[0] };
        }
        let stored = [
            i32::try_from(fields[0]).map_err(|_| invalid("POC overflow"))?,
            i32::try_from(fields[1]).map_err(|_| invalid("POC overflow"))?,
        ];
        Ok((raw, stored, mmco5_offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn poc_zero_wraps_and_only_reference_pictures_advance_history() {
        let mut sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        sps.poc_type = 0;
        sps.log2_poc = 4;
        let mut s = Slice {
            first_mb: 0,
            kind: 2,
            pps_id: 0,
            frame_num: 0,
            field: false,
            bottom: false,
            idr: true,
            idr_id: 0,
            reference: true,
            poc_lsb: 0,
            delta_bottom: 0,
            delta: [0; 2],
            no_prior_output: false,
            long_term: false,
            adaptive: false,
            mmco: Vec::new(),
            modifications: [Vec::new(), Vec::new()],
            active_refs: [1; 2],
            direct_spatial: false,
            init_idc: 0,
            weights: None,
            qp_delta: 0,
            disable_deblock: 0,
            alpha_offset: 0,
            beta_offset: 0,
            header_bits: 0,
        };
        let mut p = Poc::default();
        assert_eq!(p.compute(&sps, &s).unwrap(), [0, 0]);
        s.idr = false;
        s.poc_lsb = 6;
        assert_eq!(p.compute(&sps, &s).unwrap(), [6, 6]);
        s.poc_lsb = 12;
        assert_eq!(p.compute(&sps, &s).unwrap(), [12, 12]);
        s.poc_lsb = 2;
        assert_eq!(p.compute(&sps, &s).unwrap(), [18, 18]);
        s.reference = false;
        s.poc_lsb = 14;
        assert_eq!(p.compute(&sps, &s).unwrap(), [14, 14]);
        s.reference = true;
        s.poc_lsb = 4;
        assert_eq!(p.compute(&sps, &s).unwrap(), [20, 20]);
    }
    #[test]
    fn poc_one_and_two_handle_wrap_nonreferences_and_mmco_five() {
        let mut sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        sps.poc_type = 1;
        sps.offsets = vec![2, 3];
        sps.offset_top_bottom = 1;
        sps.offset_non_ref = -2;
        sps.log2_frame_num = 4;
        let mut slice = Slice {
            first_mb: 0,
            kind: 2,
            pps_id: 0,
            frame_num: 0,
            field: false,
            bottom: false,
            idr: true,
            idr_id: 0,
            reference: true,
            poc_lsb: 0,
            delta_bottom: 0,
            delta: [0; 2],
            no_prior_output: false,
            long_term: false,
            adaptive: false,
            mmco: Vec::new(),
            modifications: [Vec::new(), Vec::new()],
            active_refs: [1; 2],
            direct_spatial: false,
            init_idc: 0,
            weights: None,
            qp_delta: 0,
            disable_deblock: 0,
            alpha_offset: 0,
            beta_offset: 0,
            header_bits: 0,
        };
        let mut p = Poc::default();
        assert_eq!(p.compute(&sps, &slice).unwrap(), [0, 1]);
        slice.idr = false;
        slice.frame_num = 1;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [2, 3]);
        slice.frame_num = 2;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [5, 6]);
        slice.frame_num = 3;
        slice.reference = false;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [3, 4]);
        slice.reference = true;
        slice.frame_num = 15;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [37, 38]);
        slice.frame_num = 0;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [40, 41]);
        sps.poc_type = 2;
        p = Poc::default();
        slice.frame_num = 1;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [2, 2]);
        slice.reference = false;
        slice.frame_num = 2;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [3, 3]);
        slice.reference = true;
        slice.mmco = vec![(5, 0, 0)];
        slice.frame_num = 3;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [0, 0]);
        slice.mmco.clear();
        slice.frame_num = 1;
        assert_eq!(p.compute(&sps, &slice).unwrap(), [2, 2]);
    }
    #[test]
    fn reserved_weighted_biprediction_mode_is_rejected() {
        let sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        assert!(parse_pps(&[0x68, 0xce, 0x0f, 0xc8], &sps).is_ok());
        assert!(parse_pps(&[0x68, 0xce, 0xcf, 0xc8], &sps).is_err());
    }
    #[test]
    fn a_well_formed_slice_header_still_requires_idr_reference_marking() {
        let mut sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        sps.poc_type = 2;
        sps.log2_frame_num = 4;
        let pps = parse_pps(&[0x68, 0xce, 0x0f, 0xc8], &sps).unwrap();
        // first_mb=0, I slice, PPS=0, frame_num=0, idr_pic_id=0, QP delta=0, deblock=1.
        assert!(parse_slice(&[0x65, 0xb8, 0x4a, 0x80], &sps, &pps).is_ok());
        assert!(parse_slice(&[0x05, 0xb8, 0x6a], &sps, &pps).is_err());
        assert!(parse_slice(&[0x65, 0xb8, 0xca, 0x80], &sps, &pps).is_err());
    }
    #[test]
    fn the_head_of_a_slice_reads_the_same_header_as_the_whole_slice() {
        let mut sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        sps.poc_type = 2;
        sps.log2_frame_num = 4;
        let pps = parse_pps(&[0x68, 0xce, 0x0f, 0xc8], &sps).unwrap();
        let mut nal = vec![0x65, 0xb8, 0x4a, 0x80];
        nal.extend([0, 0, 3, 1, 0, 0, 3, 0, 0, 3].repeat(40));
        let show = |r: Result<Slice>| format!("{r:?}");
        for end in 1..nal.len() {
            let nal = &nal[..end];
            let whole = show(parse_payload(nal, &nal[1..], &sps, &pps));
            for head in 0..24 {
                assert_eq!(
                    show(parse_head(nal, &sps, &pps, head)),
                    whole,
                    "{end} {head}"
                );
            }
        }
        assert_eq!(slice_pps_id(&nal).unwrap(), 0);
        // Long Exp-Golomb codes keep their value: 31 leading zeros in the first code.
        assert!(slice_pps_id(&[0x65, 0, 0, 3, 0, 0]).is_err());
    }
    #[test]
    fn absent_pps_scaling_lists_use_defaults_without_an_sps_matrix() {
        // Clause 7.4.2.2: pic_scaling_matrix_present_flag=1 with every
        // list absent and no SPS matrix selects fall-back rule A (the
        // default lists), as x264 --cqm jvt streams rely on.
        let sps = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        assert!(!sps.scaling_present);
        let pps = parse_pps(&[0x68, 0xce, 0x3c, 0xc0, 0x30], &sps).unwrap();
        assert!(pps.scaling_present && pps.transform8);
        assert_eq!(pps.scaling.ScalingList4x4[0], DEFAULT_4_INTRA);
        assert_eq!(pps.scaling.ScalingList4x4[2], DEFAULT_4_INTRA);
        assert_eq!(pps.scaling.ScalingList4x4[3], DEFAULT_4_INTER);
        assert_eq!(pps.scaling.ScalingList8x8[0], DEFAULT_8_INTRA);
        assert_eq!(pps.scaling.ScalingList8x8[1], DEFAULT_8_INTER);
    }
    #[test]
    fn baseline_sps_crops_coded_height_and_reads_vui() {
        let s = parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        assert_eq!((s.width, s.height), (320, 180));
        assert!(parse_sps(&[0x67, 0x42]).is_err());
    }
}
