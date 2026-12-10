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
/// Per-reference weighted prediction parameters of one list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Weight {
    pub luma_log2_denom: u32,
    pub chroma_log2_denom: u32,
    /// `(weight, offset)` per reference picture.
    pub luma: Vec<(i32, i32)>,
    /// `[(Cb weight, Cb offset), (Cr weight, Cr offset)]` per reference.
    pub chroma: Vec<[(i32, i32); 2]>,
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
    pub sao_luma: bool,
    pub sao_chroma: bool,
    pub qp_delta: i32,
    /// `cu_chroma_qp_offset_enabled_flag` from the slice header (Rext).
    pub cu_chroma_qp_offset: bool,
    pub cb_qp_offset: i8,
    pub cr_qp_offset: i8,
    pub deblocking_disabled: bool,
    pub beta_offset_div2: i8,
    pub tc_offset_div2: i8,
    pub loop_filter_across_slices: bool,
    /// As coded: offsets into the escaped payload (see [`unescape_entry_points`]).
    pub entry_points: Vec<u32>,
    /// Active reference counts after the override flag.
    pub num_ref_l0: u32,
    pub num_ref_l1: u32,
    /// RefPicListTemp indices after list modification, when signalled.
    pub list_l0: Vec<u8>,
    pub list_l1: Vec<u8>,
    pub mvd_l1_zero: bool,
    pub cabac_init: bool,
    pub temporal_mvp: bool,
    pub collocated_from_l0: bool,
    pub collocated_ref: u32,
    pub max_merge: u32,
    pub weighted: bool,
    pub weight_l0: Weight,
    pub weight_l1: Weight,
}
pub fn ids(nal: &[u8]) -> Result<(bool, u8)> {
    let (kind, _) = nal_header(nal)?;
    if kind > 31 {
        return Err(invalid("non-VCL HEVC NAL"));
    }
    // Two flags and one Exp-Golomb code: never the whole slice.
    let data = unescape(&nal[2..nal.len().min(2 + 32)]);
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
fn weights(
    r: &mut BitReader<'_>,
    chroma: bool,
    l0: u32,
    l1: Option<u32>,
    chroma_offset_range: i32,
) -> Result<(Weight, Weight)> {
    let luma_denom = bounded(r, 7)?;
    let mut chroma_denom = luma_denom as i32;
    if chroma {
        chroma_denom = (luma_denom as i32
            + signed(r, -(luma_denom as i32), 7 - luma_denom as i32)?)
        .clamp(0, 7);
    }
    let mut lists = Vec::new();
    for count in std::iter::once(l0).chain(l1) {
        let mut luma = Vec::new();
        let mut chrom = Vec::new();
        for _ in 0..count {
            luma.push(r.flag()?);
        }
        for _ in 0..count {
            chrom.push(chroma && r.flag()?);
        }
        let mut w = Weight {
            luma_log2_denom: luma_denom,
            chroma_log2_denom: chroma_denom as u32,
            luma: vec![(1 << luma_denom, 0); count as usize],
            chroma: vec![[(1 << chroma_denom, 0); 2]; count as usize],
        };
        for i in 0..count as usize {
            if luma[i] {
                // delta_luma_weight is relative to the default 1 << denom.
                let delta = signed(r, -128, 127)?;
                w.luma[i] = ((1 << luma_denom) + delta, signed(r, -32768, 32767)?);
            }
            if chrom[i] {
                for c in &mut w.chroma[i] {
                    let delta = signed(r, -128, 127)?;
                    let weight = (1 << chroma_denom) + delta;
                    // delta_chroma_offset is relative to the offset that keeps
                    // a neutral prediction unchanged under the weight.
                    let pred =
                        chroma_offset_range - ((chroma_offset_range * weight) >> chroma_denom);
                    let delta_offset =
                        signed(r, -4 * chroma_offset_range, 4 * chroma_offset_range - 1)?;
                    *c = (
                        weight,
                        (delta_offset + pred).clamp(-chroma_offset_range, chroma_offset_range - 1),
                    );
                }
            }
        }
        lists.push(w);
    }
    let mut lists = lists.into_iter();
    let l0 = lists.next().unwrap_or_default();
    let l1 = lists.next().unwrap_or_default();
    Ok((l0, l1))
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
/// Payload bytes the header is first read from; the slice data behind it is hundreds of
/// kilobytes of a 4K picture.
const HEAD: usize = 1024;

pub fn parse(nal: &[u8], sps: &Sps, pps: &Pps) -> Result<Slice> {
    parse_head(nal, sps, pps, HEAD)
}

/// Reads the header from the first `head` payload bytes, and from the whole payload when that
/// fails, so every error and every longer header comes from the complete slice.
fn parse_head(nal: &[u8], sps: &Sps, pps: &Pps, head: usize) -> Result<Slice> {
    if nal.len().saturating_sub(2) > head
        && let Ok(slice) = parse_payload(nal, &nal[2..2 + head], sps, pps)
    {
        return Ok(slice);
    }
    parse_payload(nal, nal.get(2..).unwrap_or(&[]), sps, pps)
}

fn parse_payload(nal: &[u8], payload: &[u8], sps: &Sps, pps: &Pps) -> Result<Slice> {
    let (kind, temporal_id) = nal_header(nal)?;
    if kind > 31 || nal.len() > 64 * 1024 * 1024 {
        return Err(invalid("invalid HEVC slice NAL"));
    }
    let bytes = unescape(payload);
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
        sao_luma: false,
        sao_chroma: false,
        qp_delta: 0,
        cu_chroma_qp_offset: false,
        cb_qp_offset: 0,
        cr_qp_offset: 0,
        deblocking_disabled: false,
        beta_offset_div2: 0,
        tc_offset_div2: 0,
        loop_filter_across_slices: false,
        entry_points: Vec::new(),
        num_ref_l0: 1,
        num_ref_l1: 1,
        list_l0: Vec::new(),
        list_l1: Vec::new(),
        mvd_l1_zero: false,
        cabac_init: false,
        temporal_mvp: false,
        collocated_from_l0: true,
        collocated_ref: 0,
        max_merge: 5,
        weighted: false,
        weight_l0: Weight::default(),
        weight_l1: Weight::default(),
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
            out.num_ref_l0 = refs[0];
            out.num_ref_l1 = refs[1];
            let total = out
                .rps
                .as_ref()
                .map_or(0, |v| v.deltas.iter().filter(|v| v.1).count())
                + out.long.iter().filter(|v| v.used).count()
                + s.flags.sps_curr_pic_ref_enabled_flag() as usize;
            if p.flags.lists_modification_present_flag() != 0 && total > 1 {
                let lists = if out.slice_type == 0 { 2 } else { 1 };
                for (list, &count) in refs.iter().take(lists).enumerate() {
                    if r.flag()? {
                        let mut entries = Vec::with_capacity(count as usize);
                        for _ in 0..count {
                            let v = r.u(ceil_log2(total as u32))?;
                            if v >= total as u32 {
                                return Err(invalid("HEVC ref list entry exceeds RPS"));
                            }
                            entries.push(v as u8);
                        }
                        if list == 0 {
                            out.list_l0 = entries;
                        } else {
                            out.list_l1 = entries;
                        }
                    }
                }
            }
            if out.slice_type == 0 {
                out.mvd_l1_zero = r.flag()?;
            }
            if p.flags.cabac_init_present_flag() != 0 {
                out.cabac_init = r.flag()?;
            }
            if temporal {
                out.temporal_mvp = true;
                out.collocated_from_l0 = out.slice_type != 0 || r.flag()?;
                let count = refs[usize::from(!out.collocated_from_l0)];
                if count > 1 {
                    out.collocated_ref = bounded(&mut r, count - 1)?;
                }
            }
            if (p.flags.weighted_pred_flag() != 0 && out.slice_type == 1)
                || (p.flags.weighted_bipred_flag() != 0 && out.slice_type == 0)
            {
                out.weighted = true;
                let high_precision = s.flags.high_precision_offsets_enabled_flag() != 0;
                let chroma_range = if high_precision {
                    1i32 << (s.bit_depth_chroma_minus8 as u32 + 7)
                } else {
                    128
                };
                let (l0, l1) = weights(
                    &mut r,
                    chroma,
                    refs[0],
                    (out.slice_type == 0).then_some(refs[1]),
                    chroma_range,
                )?;
                out.weight_l0 = l0;
                out.weight_l1 = l1;
            }
            out.max_merge = 5 - bounded(&mut r, 4)?;
            if s.motion_vector_resolution_control_idc == 2 {
                let _integer_mv = r.flag()?;
            }
        }
        out.qp_delta = signed(&mut r, -128, 127)?;
        if p.flags.pps_slice_chroma_qp_offsets_present_flag() != 0 {
            out.cb_qp_offset = signed(&mut r, -12, 12)? as i8;
            out.cr_qp_offset = signed(&mut r, -12, 12)? as i8;
        }
        if p.flags.pps_slice_act_qp_offsets_present_flag() != 0 {
            for _ in 0..3 {
                signed(&mut r, -12, 12)?;
            }
        }
        if p.flags.chroma_qp_offset_list_enabled_flag() != 0 {
            out.cu_chroma_qp_offset = r.flag()?;
        }
        let over = p.flags.deblocking_filter_override_enabled_flag() != 0 && r.flag()?;
        let mut disabled = p.flags.pps_deblocking_filter_disabled_flag() != 0;
        let mut beta = p.pps_beta_offset_div2;
        let mut tc = p.pps_tc_offset_div2;
        if over {
            disabled = r.flag()?;
            if !disabled {
                beta = signed(&mut r, -6, 6)? as i8;
                tc = signed(&mut r, -6, 6)? as i8;
            }
        }
        out.sao_luma = sao_y;
        out.sao_chroma = sao_c;
        out.deblocking_disabled = disabled;
        out.beta_offset_div2 = beta;
        out.tc_offset_div2 = tc;
        // When the PPS does not allow crossing slice boundaries the flag is
        // not coded and its value is the PPS flag (spec 7.3.6.1).
        out.loop_filter_across_slices = p.flags.pps_loop_filter_across_slices_enabled_flag() != 0;
        if p.flags.pps_loop_filter_across_slices_enabled_flag() != 0
            && (sao_y || sao_c || !disabled)
        {
            out.loop_filter_across_slices = r.flag()?;
        }
    }
    if p.flags.tiles_enabled_flag() != 0 || p.flags.entropy_coding_sync_enabled_flag() != 0 {
        let count = bounded(&mut r, ctbs)?;
        if count > 0 {
            let bits = bounded(&mut r, 31)? + 1;
            let mut sum = 0u64;
            for _ in 0..count {
                let offset = r.u(bits)? as u64 + 1;
                sum += offset;
                if sum > nal.len() as u64 {
                    return Err(invalid("HEVC entry offsets exceed NAL"));
                }
                out.entry_points.push(sum as u32);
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

/// Entry points of `slice` as offsets into the unescaped payload of `nal`, the form a software
/// decoder reads. `parse` leaves them as coded (offsets into the escaped payload): converting
/// walks the whole slice, which decoding on the card never needs.
pub fn unescape_entry_points(slice: &mut Slice, nal: &[u8]) -> Result<()> {
    if slice.entry_points.is_empty() {
        return Ok(());
    }
    convert_entry_points(
        nal[2..].iter().copied(),
        nal.len() - 2,
        slice.header_bits / 8,
        &mut slice.entry_points,
    )
}

fn convert_entry_points(
    mut raw: impl Iterator<Item = u8>,
    raw_len: usize,
    header: usize,
    points: &mut [u32],
) -> Result<()> {
    let (mut escaped, mut decoded, mut zeros) = (0usize, 0usize, 0usize);
    let mut advance = |end: usize| -> Result<usize> {
        while escaped < end {
            let byte = raw
                .next()
                .ok_or_else(|| invalid("HEVC entry offset exceeds payload"))?;
            escaped += 1;
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            decoded += 1;
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        Ok(decoded)
    };
    // At most one new byte is read per iteration. The first prefix with
    // `header` emitted bytes is exactly the escaped start of CABAC payload.
    let mut raw_header = 0;
    while advance(raw_header)? < header {
        if raw_header == raw_len {
            return Err(invalid("HEVC header exceeds payload"));
        }
        raw_header += 1;
    }
    let mut previous = 0;
    for point in points {
        if *point < previous {
            return Err(invalid("HEVC entry points are not ordered"));
        }
        previous = *point;
        let upto = raw_header.saturating_add(*point as usize).min(raw_len);
        *point = u32::try_from(advance(upto)?.saturating_sub(header))
            .map_err(|_| invalid("HEVC entry point offset exceeds NAL"))?;
    }
    Ok(())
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
    /// Every head length, from one that cuts the header to one that holds it all, reads the same
    /// header as the whole slice; so does every truncated slice, errors included.
    #[test]
    fn the_head_of_a_slice_reads_the_same_header_as_the_whole_slice() {
        use rpv_core::{Demuxer, StreamKind};
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
        let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let data = &info.extradata;
        let (mut sps, mut pps, mut at) = (None, None, 23);
        for _ in 0..data[22] {
            let (kind, count) = (
                data[at] & 63,
                u16::from_be_bytes([data[at + 1], data[at + 2]]),
            );
            at += 3;
            for _ in 0..count {
                let size = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
                at += 2;
                let nal = &data[at..at + size];
                match kind {
                    33 => sps = Some(crate::syntax::sps(nal).unwrap()),
                    34 => pps = Some(crate::syntax::pps(nal).unwrap()),
                    _ => {}
                }
                at += size;
            }
        }
        let (sps, pps) = (sps.unwrap(), pps.unwrap());
        let mut compared = 0;
        while let Some(packet) = d.read_packet().unwrap() {
            if packet.stream != info.index || compared > 4000 {
                continue;
            }
            for nal in crate::nal_units(&packet.data, (data[21] & 3) as usize + 1).unwrap() {
                if nal[0] >> 1 & 63 > 31 {
                    continue;
                }
                let show = |r: Result<Slice>| format!("{r:?}");
                let full = |n: &[u8]| show(parse_payload(n, n.get(2..).unwrap_or(&[]), &sps, &pps));
                let whole = full(nal);
                for head in 0..48 {
                    assert_eq!(
                        show(parse_head(nal, &sps, &pps, head)),
                        whole,
                        "head {head}"
                    );
                }
                for cut in 2..nal.len().min(40) {
                    for head in [4, 9, 16] {
                        assert_eq!(
                            show(parse_head(&nal[..cut], &sps, &pps, head)),
                            full(&nal[..cut]),
                            "cut {cut} head {head}"
                        );
                    }
                    compared += 1;
                }
            }
        }
        assert!(compared > 500, "{compared}");
    }
    #[test]
    fn escaped_entry_points_take_one_pass_and_keep_exact_offsets() {
        let raw = [0, 0, 3, 1].repeat(1024);
        let mut points: Vec<u32> = (1..=1024).map(|i| i * 4).collect();
        let original = points.clone();
        let reads = std::cell::Cell::new(0);
        convert_entry_points(
            raw.iter().copied().inspect(|_| reads.set(reads.get() + 1)),
            raw.len(),
            3,
            &mut points,
        )
        .unwrap();
        let expected: Vec<_> = original
            .iter()
            .map(|p| {
                rpv_core::bits::unescape(&raw[..(4 + *p as usize).min(raw.len())]).len() as u32 - 3
            })
            .collect();
        assert_eq!(points, expected);
        assert!(
            reads.get() <= raw.len(),
            "entry conversion reread {} bytes for {} input bytes",
            reads.get(),
            raw.len()
        );
    }
}
