//! Quantization, segmentation, filters, global motion and film grain syntax.
use crate::{
    header::{Header, Reference},
    sequence::{Sequence, invalid},
};
use rpv_core::{Result, bits::BitReader};
pub(crate) fn quantization(r: &mut BitReader<'_>, s: &Sequence, h: &mut Header) -> Result<()> {
    let q = &mut h.quant;
    q.base_q_idx = r.u(8)? as u8;
    fn delta(r: &mut BitReader<'_>) -> Result<i8> {
        Ok(if r.flag()? { r.su(7)? as i8 } else { 0 })
    }
    q.DeltaQYDc = delta(r)?;
    if s.color.flags.mono_chrome() == 0 {
        let diff = s.color.flags.separate_uv_delta_q() != 0 && r.flag()?;
        q.flags.set_diff_uv_delta(diff as u32);
        q.DeltaQUDc = delta(r)?;
        q.DeltaQUAc = delta(r)?;
        if diff {
            q.DeltaQVDc = delta(r)?;
            q.DeltaQVAc = delta(r)?;
        } else {
            q.DeltaQVDc = q.DeltaQUDc;
            q.DeltaQVAc = q.DeltaQUAc;
        }
    }
    let matrix = r.flag()?;
    q.flags.set_using_qmatrix(matrix as u32);
    if matrix {
        q.qm_y = r.u(4)? as u8;
        q.qm_u = r.u(4)? as u8;
        q.qm_v = if s.color.flags.separate_uv_delta_q() == 0 {
            q.qm_u
        } else {
            r.u(4)? as u8
        };
    }
    Ok(())
}
pub(crate) fn segmentation(r: &mut BitReader<'_>, h: &mut Header) -> Result<()> {
    let enabled = r.flag()?;
    h.data.flags.set_segmentation_enabled(enabled as u32);
    if !enabled {
        h.segmentation = crate::data::segmentation();
        return Ok(());
    }
    let (update, map, temporal) = if h.data.primary_ref_frame == 7 {
        (true, true, false)
    } else {
        let map = r.flag()?;
        let temporal = map && r.flag()?;
        (r.flag()?, map, temporal)
    };
    h.data.flags.set_segmentation_update_data(update as u32);
    h.data.flags.set_segmentation_update_map(map as u32);
    h.data
        .flags
        .set_segmentation_temporal_update(temporal as u32);
    if update {
        for i in 0..8 {
            h.segmentation.FeatureEnabled[i] = 0;
            for j in 0..8 {
                let enabled = r.flag()?;
                h.segmentation.FeatureEnabled[i] |= (enabled as u8) << j;
                let bits = [8, 6, 6, 6, 6, 3, 0, 0][j];
                let limit = [255, 63, 63, 63, 63, 7, 0, 0][j];
                h.segmentation.FeatureData[i][j] = if !enabled {
                    0
                } else if j < 5 {
                    r.su(bits + 1)?.clamp(-limit, limit) as i16
                } else {
                    r.u(bits)?.min(limit as u32) as i16
                };
            }
        }
    }
    Ok(())
}
pub(crate) fn deltas_and_filters(
    r: &mut BitReader<'_>,
    s: &Sequence,
    h: &mut Header,
) -> Result<()> {
    let delta = h.quant.base_q_idx > 0 && r.flag()?;
    h.data.flags.set_delta_q_present(delta as u32);
    if delta {
        h.data.delta_q_res = r.u(2)? as u8;
    }
    let lf = delta && h.data.flags.allow_intrabc() == 0 && r.flag()?;
    h.data.flags.set_delta_lf_present(lf as u32);
    if lf {
        h.data.delta_lf_res = r.u(2)? as u8;
        h.data.flags.set_delta_lf_multi(r.u(1)?);
    }
    let q = &h.quant;
    h.coded_lossless = (0..8).all(|i| {
        let index = (q.base_q_idx as i32
            + if h.segmentation.FeatureEnabled[i] & 1 != 0 {
                h.segmentation.FeatureData[i][0] as i32
            } else {
                0
            })
        .clamp(0, 255);
        index == 0
            && [
                q.DeltaQYDc,
                q.DeltaQUDc,
                q.DeltaQUAc,
                q.DeltaQVDc,
                q.DeltaQVAc,
            ]
            .iter()
            .all(|&v| v == 0)
    });
    h.all_lossless = h.coded_lossless && h.width == h.upscaled;
    let mono = s.color.flags.mono_chrome() != 0;
    let intrabc = h.data.flags.allow_intrabc() != 0;
    if h.coded_lossless || intrabc {
        h.filter.loop_filter_level = [0; 4];
        h.filter.loop_filter_ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        h.filter.loop_filter_mode_deltas = [0; 2];
    } else {
        let f = &mut h.filter;
        f.loop_filter_level = [0; 4];
        f.update_ref_delta = 0;
        f.update_mode_delta = 0;
        f.loop_filter_level[0] = r.u(6)? as u8;
        f.loop_filter_level[1] = r.u(6)? as u8;
        if !mono && (f.loop_filter_level[0] != 0 || f.loop_filter_level[1] != 0) {
            f.loop_filter_level[2] = r.u(6)? as u8;
            f.loop_filter_level[3] = r.u(6)? as u8;
        }
        f.loop_filter_sharpness = r.u(3)? as u8;
        let enabled = r.flag()?;
        f.flags.set_loop_filter_delta_enabled(enabled as u32);
        let update = enabled && r.flag()?;
        f.flags.set_loop_filter_delta_update(update as u32);
        if update {
            for i in 0..8 {
                if r.flag()? {
                    f.update_ref_delta |= 1 << i;
                    f.loop_filter_ref_deltas[i] = r.su(7)? as i8;
                }
            }
            for i in 0..2 {
                if r.flag()? {
                    f.update_mode_delta |= 1 << i;
                    f.loop_filter_mode_deltas[i] = r.su(7)? as i8;
                }
            }
        }
    }
    h.cdef = crate::data::cdef();
    if !h.coded_lossless && !intrabc && s.data.flags.enable_cdef() != 0 {
        let c = &mut h.cdef;
        c.cdef_damping_minus_3 = r.u(2)? as u8;
        c.cdef_bits = r.u(2)? as u8;
        for i in 0..1usize << c.cdef_bits {
            c.cdef_y_pri_strength[i] = r.u(4)? as u8;
            let sec = r.u(2)? as u8;
            c.cdef_y_sec_strength[i] = if sec == 3 { 4 } else { sec };
            if !mono {
                c.cdef_uv_pri_strength[i] = r.u(4)? as u8;
                let sec = r.u(2)? as u8;
                c.cdef_uv_sec_strength[i] = if sec == 3 { 4 } else { sec };
            }
        }
    }
    h.restoration = crate::data::restoration();
    if !h.all_lossless && !intrabc && s.data.flags.enable_restoration() != 0 {
        for slot in &mut h.restoration.FrameRestorationType[..if mono { 1 } else { 3 }] {
            *slot = [0, 3, 1, 2][r.u(2)? as usize];
        }
        let uses = h.restoration.FrameRestorationType.iter().any(|&v| v != 0);
        let chroma = h.restoration.FrameRestorationType[1..]
            .iter()
            .any(|&v| v != 0);
        h.data.flags.set_UsesLr(uses as u32);
        h.data.flags.set_usesChromaLr(chroma as u32);
        if uses {
            let shift = if s.data.flags.use_128x128_superblock() != 0 {
                r.u(1)? + 1
            } else {
                let a = r.u(1)?;
                a + if a != 0 { r.u(1)? } else { 0 }
            };
            let uv = if s.color.subsampling_x != 0 && s.color.subsampling_y != 0 && chroma {
                r.u(1)?
            } else {
                0
            };
            let size = 256 >> (2 - shift);
            h.restoration.LoopRestorationSize =
                [size as u16, (size >> uv) as u16, (size >> uv) as u16];
        }
    }
    h.data.TxMode = if h.coded_lossless {
        0
    } else if r.flag()? {
        2
    } else {
        1
    };
    Ok(())
}
pub(crate) fn grain(
    r: &mut BitReader<'_>,
    s: &Sequence,
    h: &mut Header,
    refs: &[Option<Reference>; 8],
) -> crate::header::HeaderResult<()> {
    h.grain = crate::data::grain();
    if s.data.flags.film_grain_params_present() == 0 || (!h.show && !h.showable) {
        return Ok(());
    }
    let apply = r.flag()?;
    h.data.flags.set_apply_grain(apply as u32);
    if !apply {
        return Ok(());
    }
    let seed = r.u(16)? as u16;
    let update = h.data.frame_type != 1 || r.flag()?;
    if !update {
        let idx = r.u(3)? as usize;
        let source = refs[idx]
            .as_ref()
            .filter(|v| v.valid)
            .ok_or(crate::header::HeaderError::MissingReference)?;
        h.grain = source.header.grain;
        h.grain.grain_seed = seed;
        h.grain.film_grain_params_ref_idx = idx as u8;
        h.grain.flags.set_update_grain(0);
        return Ok(());
    }
    let g = &mut h.grain;
    g.grain_seed = seed;
    g.flags.set_update_grain(1);
    g.num_y_points = r.u(4)? as u8;
    if g.num_y_points > 14 {
        return Err(crate::header::invalid("AV1 luma grain point overflow"));
    }
    for i in 0..g.num_y_points as usize {
        g.point_y_value[i] = r.u(8)? as u8;
        g.point_y_scaling[i] = r.u(8)? as u8;
        if i > 0 && g.point_y_value[i] <= g.point_y_value[i - 1] {
            return Err(crate::header::invalid(
                "AV1 luma grain points are not increasing",
            ));
        }
    }
    let mono = s.color.flags.mono_chrome() != 0;
    let from_luma = !mono && r.flag()?;
    g.flags.set_chroma_scaling_from_luma(from_luma as u32);
    if !mono
        && !from_luma
        && !(s.color.subsampling_x != 0 && s.color.subsampling_y != 0 && g.num_y_points == 0)
    {
        g.num_cb_points = r.u(4)? as u8;
        if g.num_cb_points > 10 {
            return Err(crate::header::invalid("AV1 chroma grain point overflow"));
        }
        for i in 0..g.num_cb_points as usize {
            g.point_cb_value[i] = r.u(8)? as u8;
            g.point_cb_scaling[i] = r.u(8)? as u8;
            if i > 0 && g.point_cb_value[i] <= g.point_cb_value[i - 1] {
                return Err(crate::header::invalid(
                    "AV1 chroma grain points are not increasing",
                ));
            }
        }
        g.num_cr_points = r.u(4)? as u8;
        if g.num_cr_points > 10 {
            return Err(crate::header::invalid("AV1 chroma grain point overflow"));
        }
        for i in 0..g.num_cr_points as usize {
            g.point_cr_value[i] = r.u(8)? as u8;
            g.point_cr_scaling[i] = r.u(8)? as u8;
            if i > 0 && g.point_cr_value[i] <= g.point_cr_value[i - 1] {
                return Err(crate::header::invalid(
                    "AV1 chroma grain points are not increasing",
                ));
            }
        }
    }
    g.grain_scaling_minus_8 = r.u(2)? as u8;
    g.ar_coeff_lag = r.u(2)? as u8;
    let y = 2 * g.ar_coeff_lag as usize * (g.ar_coeff_lag as usize + 1);
    let uv = y + usize::from(g.num_y_points != 0);
    if g.num_y_points != 0 {
        for slot in &mut g.ar_coeffs_y_plus_128[..y] {
            *slot = r.u(8)? as i8;
        }
    }
    if from_luma || g.num_cb_points != 0 {
        for slot in &mut g.ar_coeffs_cb_plus_128[..uv] {
            *slot = r.u(8)? as i8;
        }
    }
    if from_luma || g.num_cr_points != 0 {
        for slot in &mut g.ar_coeffs_cr_plus_128[..uv] {
            *slot = r.u(8)? as i8;
        }
    }
    g.ar_coeff_shift_minus_6 = r.u(2)? as u8;
    g.grain_scale_shift = r.u(2)? as u8;
    if g.num_cb_points != 0 {
        g.cb_mult = r.u(8)? as u8;
        g.cb_luma_mult = r.u(8)? as u8;
        g.cb_offset = r.u(9)? as u16;
    }
    if g.num_cr_points != 0 {
        g.cr_mult = r.u(8)? as u8;
        g.cr_luma_mult = r.u(8)? as u8;
        g.cr_offset = r.u(9)? as u16;
    }
    g.flags.set_overlap_flag(r.u(1)?);
    g.flags.set_clip_to_restricted_range(r.u(1)?);
    Ok(())
}
fn subexp(r: &mut BitReader<'_>, symbols: u32) -> Result<u32> {
    let (mut i, mut base) = (0u32, 0u32);
    loop {
        let bits = if i == 0 { 3 } else { 3 + i - 1 };
        if bits > 20 {
            return Err(invalid("AV1 subexponential overflow"));
        }
        let range = 1 << bits;
        if symbols <= base + 3 * range {
            return Ok(base + r.ns(symbols - base)?);
        }
        if r.flag()? {
            i += 1;
            base += range;
        } else {
            return Ok(base + r.u(bits)?);
        }
    }
}
fn signed_subexp(r: &mut BitReader<'_>, low: i32, high: i32, prior: i32) -> Result<i32> {
    if !(low..high).contains(&prior) {
        return Err(invalid("AV1 global motion reference outside coding range"));
    }
    let count = (high - low) as u32;
    let prior = (prior - low) as u32;
    let value = subexp(r, count)?;
    let inverse = |center: u32| {
        if value > 2 * center {
            value
        } else if value & 1 != 0 {
            center - value.div_ceil(2)
        } else {
            center + value / 2
        }
    };
    Ok(low
        + if 2 * prior <= count {
            inverse(prior)
        } else {
            count - 1 - inverse(count - 1 - prior)
        } as i32)
}
pub(crate) fn motion(
    r: &mut BitReader<'_>,
    h: &mut Header,
    previous: &ash::vk::native::StdVideoAV1GlobalMotion,
) -> Result<()> {
    if matches!(h.data.frame_type, 0 | 2) {
        return Ok(());
    }
    for reference in 1..8 {
        let kind = if !r.flag()? {
            0
        } else if r.flag()? {
            2
        } else if r.flag()? {
            1
        } else {
            3
        };
        h.motion.GmType[reference] = kind;
        let mut parameter = |index: usize| -> Result<()> {
            let (abs, precision) = if index >= 2 {
                (12, 15)
            } else if kind == 1 {
                let low = u32::from(h.data.flags.allow_high_precision_mv() == 0);
                (9 - low, 3 - low)
            } else {
                (12, 6)
            };
            let shift = 16 - precision;
            let diagonal = index % 3 == 2;
            let prior = (previous.gm_params[reference][index] >> shift)
                - if diagonal { 1 << precision } else { 0 };
            let maximum = 1 << abs;
            let v = signed_subexp(r, -maximum, maximum + 1, prior)?;
            h.motion.gm_params[reference][index] =
                (v << shift) + if diagonal { 1 << 16 } else { 0 };
            Ok(())
        };
        if kind >= 2 {
            parameter(2)?;
            parameter(3)?;
            if kind == 3 {
                parameter(4)?;
                parameter(5)?;
            }
        }
        if kind >= 1 {
            parameter(0)?;
            parameter(1)?;
        }
        if kind == 2 {
            h.motion.gm_params[reference][4] = -h.motion.gm_params[reference][3];
            h.motion.gm_params[reference][5] = h.motion.gm_params[reference][2];
        }
    }
    Ok(())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    fn inherited_grain_without_its_reference_is_recoverable_reference_loss() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
        let d = rpv_bridge::BridgeDemuxer::open(&root).unwrap();
        let mut seq = rpv_av1_sequence(
            d.streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap(),
        );
        seq.data.flags.set_film_grain_params_present(1);
        let mut h = Header {
            show: true,
            ..Default::default()
        };
        h.data.frame_type = 1;
        assert!(matches!(
            grain(
                &mut BitReader::new(&[0x80, 0, 0]),
                &seq,
                &mut h,
                &std::array::from_fn(|_| None)
            ),
            Err(crate::header::HeaderError::MissingReference)
        ));
    }
    fn rpv_av1_sequence(info: &rpv_core::StreamInfo) -> Sequence {
        (*crate::Parser::new(info).unwrap().initial_params().unwrap()).clone()
    }
}
