//! HEVC slice segment headers, with bounded reference and entry-point counts.
use crate::{
    rps::Rps,
    syntax::{Pps, Sps, bounded, invalid, nal_header},
};
use rpv_core::{
    Result,
    bits::{BitReader, unescape},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LongRef {
    pub lsb: u32,
    pub used: bool,
    pub cycle: Option<u32>,
}
#[derive(Clone, Debug)]
pub struct Slice {
    pub kind: u8,
    pub temporal_id: u8,
    pub first: bool,
    pub dependent: bool,
    pub address: u32,
    pub pps_id: u8,
    pub slice_type: u8,
    pub output: bool,
    pub no_output_prior: bool,
    pub poc_lsb: u32,
    pub rps: Option<Rps>,
    pub rps_from_sps: bool,
    pub rps_bits: u16,
    pub long: Vec<LongRef>,
    pub header_bits: usize,
}
pub fn ids(nal: &[u8]) -> Result<(bool, u8)> {
    let (kind, _) = nal_header(nal)?;
    if kind > 31 {
        return Err(invalid("non-VCL HEVC NAL"));
    }
    let data = unescape(&nal[2..]);
    let mut r = BitReader::new(&data);
    let first = r.flag()?;
    if (16..=23).contains(&kind) {
        r.flag()?;
    }
    Ok((first, bounded(&mut r, 63)? as u8))
}
fn ceil_log2(v: u32) -> u32 {
    if v <= 1 {
        0
    } else {
        32 - (v - 1).leading_zeros()
    }
}
fn signed(r: &mut BitReader<'_>, lo: i32, hi: i32) -> Result<i32> {
    let x = r.se()?;
    if !(lo..=hi).contains(&x) {
        return Err(invalid("HEVC slice signed field out of range"));
    }
    Ok(x)
}
fn weights(r: &mut BitReader<'_>, chroma: bool, l0: u32, l1: Option<u32>) -> Result<()> {
    let denom = bounded(r, 7)? as i32;
    if chroma {
        signed(r, -denom, 7 - denom)?;
    }
    for count in std::iter::once(l0).chain(l1) {
        let mut luma = Vec::new();
        let mut chrom = Vec::new();
        for _ in 0..count {
            luma.push(r.flag()?);
        }
        for _ in 0..count {
            chrom.push(chroma && r.flag()?);
        }
        for i in 0..count as usize {
            if luma[i] {
                signed(r, -128, 127)?;
                signed(r, -32768, 32767)?;
            }
            if chrom[i] {
                for _ in 0..2 {
                    signed(r, -128, 127)?;
                    signed(r, -32768, 32767)?;
                }
            }
        }
    }
    Ok(())
}
pub fn ctb_count(sps: &Sps) -> Result<u32> {
    let s = &sps.data;
    let min = s.log2_min_luma_coding_block_size_minus3 as u32 + 3;
    let log = min + s.log2_diff_max_min_luma_coding_block_size as u32;
    if min > 6 || log > 6 || sps.coded_width == 0 || sps.coded_height == 0 {
        return Err(invalid("HEVC coding block geometry"));
    }
    sps.coded_width
        .div_ceil(1 << log)
        .checked_mul(sps.coded_height.div_ceil(1 << log))
        .ok_or_else(|| invalid("HEVC CTB count overflow"))
}
pub fn slice_limit(sps: &Sps) -> Result<usize> {
    let level = [16, 16, 20, 30, 40, 75, 75, 200, 200, 200, 600, 600, 600];
    let max = level
        .get(sps.profile.general_level_idc as usize)
        .copied()
        .unwrap_or(1800);
    Ok(ctb_count(sps)?.min(max) as usize)
}
pub fn parse(nal: &[u8], sps: &Sps, pps: &Pps) -> Result<Slice> {
    let (kind, temporal_id) = nal_header(nal)?;
    if kind > 31 || nal.len() > 64 * 1024 * 1024 {
        return Err(invalid("invalid HEVC slice NAL"));
    }
    let bytes = unescape(&nal[2..]);
    let mut r = BitReader::new(&bytes);
    let s = &sps.data;
    let p = &pps.data;
    let first = r.flag()?;
    let no_output_prior = (16..=23).contains(&kind) && r.flag()?;
    let pps_id = bounded(&mut r, 63)? as u8;
    if pps_id != p.pps_pic_parameter_set_id || p.pps_seq_parameter_set_id != sps.id {
        return Err(invalid("HEVC slice parameters disagree"));
    }
    let ctbs = ctb_count(sps)?;
    let dependent = !first && p.flags.dependent_slice_segments_enabled_flag() != 0 && r.flag()?;
    let address = if first { 0 } else { r.u(ceil_log2(ctbs))? };
    if address >= ctbs || (!first && address == 0) {
        return Err(invalid("HEVC slice address exceeds picture"));
    }
    let mut out = Slice {
        kind,
        temporal_id,
        first,
        dependent,
        address,
        pps_id,
        slice_type: 2,
        output: true,
        no_output_prior,
        poc_lsb: 0,
        rps: None,
        rps_from_sps: false,
        rps_bits: 0,
        long: Vec::new(),
        header_bits: 0,
    };
    if !dependent {
        r.u(p.num_extra_slice_header_bits as u32)?;
        out.slice_type = bounded(&mut r, 2)? as u8;
        if p.flags.output_flag_present_flag() != 0 {
            out.output = r.flag()?;
        }
        if sps.separate {
            r.u(2)?;
        }
        let mut temporal = false;
        if !matches!(kind, 19 | 20) {
            let pocbits = s.log2_max_pic_order_cnt_lsb_minus4 as u32 + 4;
            out.poc_lsb = r.u(pocbits)?;
            out.rps_from_sps = r.flag()?;
            if out.rps_from_sps {
                if sps.rps.is_empty() {
                    return Err(invalid("HEVC SPS has no selected RPS"));
                }
                let idx = r.u(ceil_log2(sps.rps.len() as u32))? as usize;
                out.rps = Some(
                    sps.rps
                        .get(idx)
                        .ok_or_else(|| invalid("HEVC RPS index"))?
                        .clone(),
                );
            } else {
                let before = r.position();
                out.rps = Some(crate::rps::parse(&mut r, &sps.rps, true)?);
                out.rps_bits = u16::try_from(r.position() - before)
                    .map_err(|_| invalid("HEVC RPS header too large"))?;
            }
            if s.flags.long_term_ref_pics_present_flag() != 0 {
                let fromsps = if s.num_long_term_ref_pics_sps > 0 {
                    bounded(&mut r, s.num_long_term_ref_pics_sps as u32)?
                } else {
                    0
                };
                let extra = bounded(&mut r, 32 - fromsps)?;
                let mut cycle = 0u32;
                for i in 0..fromsps + extra {
                    let (lsb, used) = if i < fromsps {
                        let idx = r.u(ceil_log2(s.num_long_term_ref_pics_sps as u32))?;
                        if idx >= s.num_long_term_ref_pics_sps as u32 {
                            return Err(invalid("HEVC long-term index"));
                        }
                        (
                            sps.long_term.lt_ref_pic_poc_lsb_sps[idx as usize],
                            sps.long_term.used_by_curr_pic_lt_sps_flag >> idx & 1 != 0,
                        )
                    } else {
                        (r.u(pocbits)?, r.flag()?)
                    };
                    let c = long_cycle(&mut r, &mut cycle, i, fromsps)?;
                    out.long.push(LongRef {
                        lsb,
                        used,
                        cycle: c,
                    });
                }
            }
            if s.flags.sps_temporal_mvp_enabled_flag() != 0 {
                temporal = r.flag()?;
            }
        }
        let chroma = sps.chroma != 0 && !sps.separate;
        let (mut sao_y, mut sao_c) = (false, false);
        if s.flags.sample_adaptive_offset_enabled_flag() != 0 {
            sao_y = r.flag()?;
            sao_c = chroma && r.flag()?;
        }
        if out.slice_type < 2 {
            let mut refs = [
                p.num_ref_idx_l0_default_active_minus1 as u32 + 1,
                p.num_ref_idx_l1_default_active_minus1 as u32 + 1,
            ];
            if r.flag()? {
                refs[0] = bounded(&mut r, 14)? + 1;
                if out.slice_type == 0 {
                    refs[1] = bounded(&mut r, 14)? + 1;
                }
            }
            let total = out
                .rps
                .as_ref()
                .map_or(0, |v| v.deltas.iter().filter(|v| v.1).count())
                + out.long.iter().filter(|v| v.used).count()
                + s.flags.sps_curr_pic_ref_enabled_flag() as usize;
            if p.flags.lists_modification_present_flag() != 0 && total > 1 {
                for &count in refs.iter().take(if out.slice_type == 0 { 2 } else { 1 }) {
                    if r.flag()? {
                        for _ in 0..count {
                            if r.u(ceil_log2(total as u32))? >= total as u32 {
                                return Err(invalid("HEVC ref list entry exceeds RPS"));
                            }
                        }
                    }
                }
            }
            if out.slice_type == 0 {
                r.flag()?;
            }
            if p.flags.cabac_init_present_flag() != 0 {
                r.flag()?;
            }
            if temporal {
                let froml0 = out.slice_type != 0 || r.flag()?;
                let count = refs[usize::from(!froml0)];
                if count > 1 {
                    bounded(&mut r, count - 1)?;
                }
            }
            if (p.flags.weighted_pred_flag() != 0 && out.slice_type == 1)
                || (p.flags.weighted_bipred_flag() != 0 && out.slice_type == 0)
            {
                weights(
                    &mut r,
                    chroma,
                    refs[0],
                    (out.slice_type == 0).then_some(refs[1]),
                )?;
            }
            bounded(&mut r, 4)?;
            if s.motion_vector_resolution_control_idc == 2 {
                r.flag()?;
            }
        }
        signed(&mut r, -128, 127)?;
        if p.flags.pps_slice_chroma_qp_offsets_present_flag() != 0 {
            signed(&mut r, -12, 12)?;
            signed(&mut r, -12, 12)?;
        }
        if p.flags.pps_slice_act_qp_offsets_present_flag() != 0 {
            for _ in 0..3 {
                signed(&mut r, -12, 12)?;
            }
        }
        if p.flags.chroma_qp_offset_list_enabled_flag() != 0 {
            r.flag()?;
        }
        let over = p.flags.deblocking_filter_override_enabled_flag() != 0 && r.flag()?;
        let mut disabled = p.flags.pps_deblocking_filter_disabled_flag() != 0;
        if over {
            disabled = r.flag()?;
            if !disabled {
                signed(&mut r, -6, 6)?;
                signed(&mut r, -6, 6)?;
            }
        }
        if p.flags.pps_loop_filter_across_slices_enabled_flag() != 0
            && (sao_y || sao_c || !disabled)
        {
            r.flag()?;
        }
    }
    if p.flags.tiles_enabled_flag() != 0 || p.flags.entropy_coding_sync_enabled_flag() != 0 {
        let count = bounded(&mut r, ctbs)?;
        if count > 0 {
            let bits = bounded(&mut r, 31)? + 1;
            let mut sum = 0u64;
            for _ in 0..count {
                sum += r.u(bits)? as u64 + 1;
                if sum > nal.len() as u64 {
                    return Err(invalid("HEVC entry offsets exceed NAL"));
                }
            }
        }
    }
    if p.flags.slice_segment_header_extension_present_flag() != 0 {
        let len = bounded(&mut r, (bytes.len().min(1024 * 1024)) as u32)?;
        for _ in 0..len {
            r.u(8)?;
        }
    }
    if !r.flag()? {
        return Err(invalid("HEVC header has no alignment one bit"));
    }
    while !r.position().is_multiple_of(8) {
        if r.flag()? {
            return Err(invalid("HEVC alignment padding"));
        }
    }
    if r.bits_left() == 0 {
        return Err(invalid("HEVC slice has no payload"));
    }
    out.header_bits = r.position();
    Ok(out)
}

fn long_cycle(r: &mut BitReader<'_>, cycle: &mut u32, i: u32, fromsps: u32) -> Result<Option<u32>> {
    if i == 0 || i == fromsps {
        *cycle = 0;
    }
    let present = r.flag()?;
    Ok(if present {
        let v = bounded(r, 65535)?;
        *cycle = if i == 0 || i == fromsps {
            v
        } else {
            cycle
                .checked_add(v)
                .ok_or_else(|| invalid("HEVC long-term cycle overflow"))?
        };
        Some(*cycle)
    } else {
        None
    })
}
#[cfg(test)]
mod review_tests {
    use super::*;
    #[test]
    fn extra_long_term_group_resets_cycle_even_when_the_first_cycle_is_absent() {
        let mut r = BitReader::new(&[0b10011001, 0b01000000]);
        let mut cycle = 0;
        assert_eq!(long_cycle(&mut r, &mut cycle, 0, 1).unwrap(), Some(5));
        assert_eq!(long_cycle(&mut r, &mut cycle, 1, 1).unwrap(), None);
        assert_eq!(long_cycle(&mut r, &mut cycle, 2, 1).unwrap(), Some(1));
    }
}
