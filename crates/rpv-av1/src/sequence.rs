//! AV1 section 5.5; decoder model fields remain owned for later frame headers.
use crate::data::{self, SequenceData};
use ash::vk::native as n;
use rpv_core::{Error, Result, bits::BitReader};
pub(crate) fn invalid(s: &str) -> Error {
    Error::Invalid(s.into())
}
pub(crate) fn trailing(r: &mut BitReader<'_>) -> Result<()> {
    if !r.flag()? {
        return Err(invalid("AV1 trailing one bit missing"));
    }
    while r.bits_left() > 0 {
        let count = r.bits_left().min(32) as u32;
        if r.u(count)? != 0 {
            return Err(invalid("AV1 nonzero trailing padding"));
        }
    }
    Ok(())
}
#[derive(Clone, Debug)]
pub struct OperatingPoint {
    pub idc: u16,
    pub level: u8,
    pub tier: bool,
    pub model: bool,
    pub initial_delay: Option<u8>,
}
#[derive(Clone, Debug)]
pub struct DecoderModel {
    pub removal_bits: u8,
    pub presentation_bits: u8,
}
#[derive(Clone, Debug)]
pub struct Sequence {
    pub data: SequenceData,
    pub color: n::StdVideoAV1ColorConfig,
    pub timing: Option<n::StdVideoAV1TimingInfo>,
    pub model: Option<DecoderModel>,
    pub ops: Vec<OperatingPoint>,
    pub profile: u8,
    pub depth: u8,
    pub width: u32,
    pub height: u32,
    pub order_bits: u8,
}
impl Sequence {
    pub fn with_std<T>(&self, f: impl FnOnce(&n::StdVideoAV1SequenceHeader) -> T) -> T {
        let mut v = self.data.native();
        v.pColorConfig = &self.color;
        v.pTimingInfo = self.timing.as_ref().map_or(std::ptr::null(), |t| t);
        f(&v)
    }
    pub fn includes(&self, temporal: u8, spatial: u8) -> bool {
        let id = self.ops[0].idc;
        id == 0 || (id & (1 << temporal) != 0 && id & (1 << (spatial + 8)) != 0)
    }
}
pub fn parse(payload: &[u8]) -> Result<Sequence> {
    if payload.len() > 1024 * 1024 {
        return Err(invalid("AV1 sequence header exceeds limit"));
    }
    let mut r = BitReader::new(payload);
    let mut d = SequenceData::default();
    let profile = r.u(3)? as u8;
    if profile > 2 {
        return Err(invalid("reserved AV1 profile"));
    }
    d.seq_profile = profile as u32;
    let still = r.flag()?;
    let reduced = r.flag()?;
    if reduced && !still {
        return Err(invalid("reduced AV1 sequence is not a still picture"));
    }
    d.flags.set_still_picture(still as u32);
    d.flags.set_reduced_still_picture_header(reduced as u32);
    let (mut timing, mut model, mut ops) = (None, None, Vec::new());
    if reduced {
        ops.push(OperatingPoint {
            idc: 0,
            level: r.u(5)? as u8,
            tier: false,
            model: false,
            initial_delay: None,
        });
    } else {
        let has_timing = r.flag()?;
        d.flags.set_timing_info_present_flag(has_timing as u32);
        let mut delay_bits = 0;
        if has_timing {
            let mut t = data::timing();
            t.num_units_in_display_tick = r.u(32)?;
            t.time_scale = r.u(32)?;
            if t.num_units_in_display_tick == 0 || t.time_scale == 0 {
                return Err(invalid("zero AV1 timing denominator"));
            }
            let equal = r.flag()?;
            t.flags.set_equal_picture_interval(equal as u32);
            if equal {
                t.num_ticks_per_picture_minus_1 = r.uvlc()?;
            }
            timing = Some(t);
            if r.flag()? {
                delay_bits = r.u(5)? + 1;
                let tick = r.u(32)?;
                if tick == 0 {
                    return Err(invalid("zero AV1 decoder tick"));
                }
                model = Some(DecoderModel {
                    removal_bits: (r.u(5)? + 1) as u8,
                    presentation_bits: (r.u(5)? + 1) as u8,
                });
            }
        }
        let initial = r.flag()?;
        d.flags
            .set_initial_display_delay_present_flag(initial as u32);
        let count = r.u(5)? + 1;
        for _ in 0..count {
            let idc = r.u(12)? as u16;
            let level = r.u(5)? as u8;
            let tier = level > 7 && r.flag()?;
            let has_model = model.is_some() && r.flag()?;
            if has_model {
                r.u(delay_bits)?;
                r.u(delay_bits)?;
                r.flag()?;
            }
            let initial_delay = if initial && r.flag()? {
                Some(r.u(4)? as u8)
            } else {
                None
            };
            ops.push(OperatingPoint {
                idc,
                level,
                tier,
                model: has_model,
                initial_delay,
            });
        }
    }
    d.frame_width_bits_minus_1 = r.u(4)? as u8;
    d.frame_height_bits_minus_1 = r.u(4)? as u8;
    d.max_frame_width_minus_1 = r.u(d.frame_width_bits_minus_1 as u32 + 1)? as u16;
    d.max_frame_height_minus_1 = r.u(d.frame_height_bits_minus_1 as u32 + 1)? as u16;
    let ids = !reduced && r.flag()?;
    d.flags.set_frame_id_numbers_present_flag(ids as u32);
    if ids {
        d.delta_frame_id_length_minus_2 = r.u(4)? as u8;
        d.additional_frame_id_length_minus_1 = r.u(3)? as u8;
        if d.delta_frame_id_length_minus_2 as u32 + d.additional_frame_id_length_minus_1 as u32 + 3
            > 16
        {
            return Err(invalid("AV1 frame ID exceeds sixteen bits"));
        }
    }
    d.flags.set_use_128x128_superblock(r.u(1)?);
    d.flags.set_enable_filter_intra(r.u(1)?);
    d.flags.set_enable_intra_edge_filter(r.u(1)?);
    d.seq_force_screen_content_tools = 2;
    d.seq_force_integer_mv = 2;
    let mut order_bits = 0;
    if !reduced {
        d.flags.set_enable_interintra_compound(r.u(1)?);
        d.flags.set_enable_masked_compound(r.u(1)?);
        d.flags.set_enable_warped_motion(r.u(1)?);
        d.flags.set_enable_dual_filter(r.u(1)?);
        let order = r.flag()?;
        d.flags.set_enable_order_hint(order as u32);
        if order {
            d.flags.set_enable_jnt_comp(r.u(1)?);
            d.flags.set_enable_ref_frame_mvs(r.u(1)?);
        }
        if !r.flag()? {
            d.seq_force_screen_content_tools = r.u(1)? as u8;
        }
        if d.seq_force_screen_content_tools > 0 && !r.flag()? {
            d.seq_force_integer_mv = r.u(1)? as u8;
        }
        if order {
            d.order_hint_bits_minus_1 = r.u(3)? as u8;
            order_bits = d.order_hint_bits_minus_1 + 1;
        }
    }
    d.flags.set_enable_superres(r.u(1)?);
    d.flags.set_enable_cdef(r.u(1)?);
    d.flags.set_enable_restoration(r.u(1)?);
    let mut color = data::color();
    let high = r.flag()?;
    color.BitDepth = if profile == 2 && high {
        if r.flag()? { 12 } else { 10 }
    } else if high {
        10
    } else {
        8
    };
    let mono = profile != 1 && r.flag()?;
    color.flags.set_mono_chrome(mono as u32);
    let description = r.flag()?;
    color
        .flags
        .set_color_description_present_flag(description as u32);
    if description {
        color.color_primaries = r.u(8)?;
        color.transfer_characteristics = r.u(8)?;
        color.matrix_coefficients = r.u(8)?;
    } else {
        color.color_primaries = 2;
        color.transfer_characteristics = 2;
        color.matrix_coefficients = 2;
    }
    if mono {
        color.flags.set_color_range(r.u(1)?);
        color.subsampling_x = 1;
        color.subsampling_y = 1;
    } else {
        if color.color_primaries == 1
            && color.transfer_characteristics == 13
            && color.matrix_coefficients == 0
        {
            color.flags.set_color_range(1);
        } else {
            color.flags.set_color_range(r.u(1)?);
            match profile {
                0 => {
                    color.subsampling_x = 1;
                    color.subsampling_y = 1;
                }
                1 => {}
                _ => {
                    if color.BitDepth == 12 {
                        color.subsampling_x = r.u(1)? as u8;
                        if color.subsampling_x != 0 {
                            color.subsampling_y = r.u(1)? as u8;
                        }
                    } else {
                        color.subsampling_x = 1;
                    }
                }
            }
            if color.subsampling_x != 0 && color.subsampling_y != 0 {
                color.chroma_sample_position = r.u(2)?;
            }
        }
        color.flags.set_separate_uv_delta_q(r.u(1)?);
    }
    d.flags.set_film_grain_params_present(r.u(1)?);
    trailing(&mut r)?;
    Ok(Sequence {
        profile,
        depth: color.BitDepth,
        width: d.max_frame_width_minus_1 as u32 + 1,
        height: d.max_frame_height_minus_1 as u32 + 1,
        order_bits,
        data: d,
        color,
        timing,
        model,
        ops,
    })
}
