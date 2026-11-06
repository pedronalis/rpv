//! VP9 section 6.2 uncompressed headers; entropy-coded bytes remain untouched.
use crate::{data, invalid};
use ash::vk::native as n;
use rpv_core::{Result, bits::BitReader};
#[derive(Clone, Debug)]
pub struct Header {
    pub data: data::PictureData,
    pub color: n::StdVideoVP9ColorConfig,
    pub filter: n::StdVideoVP9LoopFilter,
    pub segmentation: n::StdVideoVP9Segmentation,
    pub width: u32,
    pub height: u32,
    pub render: [u32; 2],
    pub refs: [u8; 3],
    pub show: bool,
    pub show_existing: Option<u8>,
    pub header_bytes: u32,
    pub compressed_bytes: u32,
}
impl Default for Header {
    fn default() -> Self {
        let mut filter = data::filter();
        filter.flags.set_loop_filter_delta_enabled(1);
        filter.loop_filter_ref_deltas = [1, 0, -1, -1];
        Self {
            data: Default::default(),
            color: data::color(),
            filter,
            segmentation: data::segmentation(),
            width: 0,
            height: 0,
            render: [0; 2],
            refs: [0; 3],
            show: false,
            show_existing: None,
            header_bytes: 0,
            compressed_bytes: 0,
        }
    }
}
impl Header {
    pub fn with_std<T>(&self, f: impl FnOnce(&n::StdVideoDecodeVP9PictureInfo) -> T) -> T {
        let mut d = self.data.native();
        d.pColorConfig = &self.color;
        d.pLoopFilter = &self.filter;
        d.pSegmentation = &self.segmentation;
        f(&d)
    }
}
fn signed(r: &mut BitReader<'_>, bits: u32) -> Result<i32> {
    let v = r.u(bits)? as i32;
    Ok(if r.flag()? { -v } else { v })
}
fn sync(r: &mut BitReader<'_>) -> Result<()> {
    if r.u(24)? != 0x498342 {
        return Err(invalid("VP9 sync code"));
    }
    Ok(())
}
fn color(r: &mut BitReader<'_>, h: &mut Header) -> Result<()> {
    let p = h.data.profile;
    let c = &mut h.color;
    *c = data::color();
    c.BitDepth = if p >= 2 {
        if r.flag()? { 12 } else { 10 }
    } else {
        8
    };
    c.color_space = r.u(3)?;
    if c.color_space != 7 {
        c.flags.set_color_range(r.u(1)?);
        if p & 1 != 0 {
            c.subsampling_x = r.u(1)? as u8;
            c.subsampling_y = r.u(1)? as u8;
            if r.flag()? {
                return Err(invalid("VP9 reserved color bit"));
            }
        } else {
            c.subsampling_x = 1;
            c.subsampling_y = 1;
        }
    } else {
        if p & 1 == 0 {
            return Err(invalid("VP9 RGB requires odd profile"));
        }
        c.flags.set_color_range(1);
        if r.flag()? {
            return Err(invalid("VP9 reserved RGB bit"));
        }
    }
    Ok(())
}
fn size(r: &mut BitReader<'_>, h: &mut Header) -> Result<()> {
    h.width = r.u(16)? + 1;
    h.height = r.u(16)? + 1;
    Ok(())
}
fn render(r: &mut BitReader<'_>, h: &mut Header) -> Result<()> {
    h.render = if r.flag()? {
        [r.u(16)? + 1, r.u(16)? + 1]
    } else {
        [h.width, h.height]
    };
    Ok(())
}
pub fn parse(
    bytes: &[u8],
    previous: Option<&Header>,
    refs: &[Option<std::sync::Arc<Header>>; 8],
) -> Result<Header> {
    let mut r = BitReader::new(bytes);
    if r.u(2)? != 2 {
        return Err(invalid("VP9 frame marker"));
    }
    let profile = r.u(1)? + (r.u(1)? << 1);
    if profile == 3 && r.flag()? {
        return Err(invalid("VP9 reserved profile bit"));
    }
    let mut h = Header::default();
    h.data.profile = profile;
    if r.flag()? {
        let idx = r.u(3)? as u8;
        let old = refs[idx as usize]
            .as_ref()
            .ok_or_else(|| invalid("VP9 existing reference missing"))?;
        h = (**old).clone();
        h.show_existing = Some(idx);
        h.show = true;
        h.data.refresh_frame_flags = 0;
        h.header_bytes = r.position().div_ceil(8) as u32;
        return Ok(h);
    }
    if let Some(old) = previous {
        h.color = old.color;
        h.filter = old.filter;
        h.segmentation = old.segmentation;
    }
    h.data.frame_type = r.u(1)?;
    h.show = r.flag()?;
    h.data.flags.set_show_frame(h.show as u32);
    let resilient = r.flag()?;
    h.data.flags.set_error_resilient_mode(resilient as u32);
    let key = h.data.frame_type == 0;
    let intra = if key {
        sync(&mut r)?;
        color(&mut r, &mut h)?;
        size(&mut r, &mut h)?;
        render(&mut r, &mut h)?;
        h.data.refresh_frame_flags = 255;
        true
    } else {
        let intra = !h.show && r.flag()?;
        h.data.flags.set_intra_only(intra as u32);
        h.data.reset_frame_context = if resilient { 0 } else { r.u(2)? as u8 };
        if intra {
            sync(&mut r)?;
            if profile > 0 {
                color(&mut r, &mut h)?;
            } else {
                h.color = data::color();
                h.color.BitDepth = 8;
                h.color.subsampling_x = 1;
                h.color.subsampling_y = 1;
                h.color.color_space = 1;
            }
            h.data.refresh_frame_flags = r.u(8)? as u8;
            size(&mut r, &mut h)?;
            render(&mut r, &mut h)?;
        } else {
            h.data.refresh_frame_flags = r.u(8)? as u8;
            for i in 0..3 {
                h.refs[i] = r.u(3)? as u8;
                h.data.ref_frame_sign_bias_mask |= (r.u(1)? as u8) << (i + 1);
            }
            let mut found = false;
            for i in 0..3 {
                let old = refs[h.refs[i] as usize]
                    .as_ref()
                    .ok_or_else(|| invalid("VP9 reference missing"))?;
                if r.flag()? {
                    h.width = old.width;
                    h.height = old.height;
                    found = true;
                    break;
                }
            }
            if !found {
                size(&mut r, &mut h)?;
            }
            render(&mut r, &mut h)?;
            if !h.refs.iter().any(|&i| {
                refs[i as usize].as_ref().is_some_and(|a| {
                    h.width * 2 >= a.width
                        && h.height * 2 >= a.height
                        && h.width <= a.width * 16
                        && h.height <= a.height * 16
                })
            }) {
                return Err(invalid("VP9 reference scaling limits"));
            }
            h.data.flags.set_allow_high_precision_mv(r.u(1)?);
            h.data.interpolation_filter = if r.flag()? {
                4
            } else {
                [1, 0, 2, 3][r.u(2)? as usize]
            };
        }
        intra
    };
    if h.color.BitDepth == 0 {
        return Err(invalid("VP9 frame before color configuration"));
    }
    if !resilient {
        h.data.flags.set_refresh_frame_context(r.u(1)?);
        h.data.flags.set_frame_parallel_decoding_mode(r.u(1)?);
    } else {
        h.data.flags.set_frame_parallel_decoding_mode(1);
    }
    h.data.frame_context_idx = r.u(2)? as u8;
    if intra || resilient {
        h.filter = data::filter();
        h.filter.flags.set_loop_filter_delta_enabled(1);
        h.filter.loop_filter_ref_deltas = [1, 0, -1, -1];
        h.segmentation = data::segmentation();
        h.data.ref_frame_sign_bias_mask = 0;
    }
    let use_previous = previous
        .is_some_and(|a| a.width == h.width && a.height == h.height && a.show)
        && !resilient
        && !intra;
    h.data.flags.set_UsePrevFrameMvs(use_previous as u32);
    let f = &mut h.filter;
    f.update_ref_delta = 0;
    f.update_mode_delta = 0;
    f.loop_filter_level = r.u(6)? as u8;
    f.loop_filter_sharpness = r.u(3)? as u8;
    let enabled = r.flag()?;
    f.flags.set_loop_filter_delta_enabled(enabled as u32);
    let update = enabled && r.flag()?;
    f.flags.set_loop_filter_delta_update(update as u32);
    if update {
        for i in 0..4 {
            if r.flag()? {
                f.update_ref_delta |= 1 << i;
                f.loop_filter_ref_deltas[i] = signed(&mut r, 6)? as i8;
            }
        }
        for i in 0..2 {
            if r.flag()? {
                f.update_mode_delta |= 1 << i;
                f.loop_filter_mode_deltas[i] = signed(&mut r, 6)? as i8;
            }
        }
    }
    h.data.base_q_idx = r.u(8)? as u8;
    let mut delta = || -> Result<i8> {
        Ok(if r.flag()? {
            signed(&mut r, 4)? as i8
        } else {
            0
        })
    };
    h.data.delta_q_y_dc = delta()?;
    h.data.delta_q_uv_dc = delta()?;
    h.data.delta_q_uv_ac = delta()?;
    let enabled = r.flag()?;
    h.data.flags.set_segmentation_enabled(enabled as u32);
    let seg = &mut h.segmentation;
    seg.flags.set_segmentation_update_map(0);
    seg.flags.set_segmentation_temporal_update(0);
    seg.flags.set_segmentation_update_data(0);
    if enabled {
        let update = r.flag()?;
        seg.flags.set_segmentation_update_map(update as u32);
        if update {
            for i in 0..7 {
                seg.segmentation_tree_probs[i] = if r.flag()? { r.u(8)? as u8 } else { 255 };
            }
            let temporal = r.flag()?;
            seg.flags.set_segmentation_temporal_update(temporal as u32);
            for i in 0..3 {
                seg.segmentation_pred_prob[i] = if temporal && r.flag()? {
                    r.u(8)? as u8
                } else {
                    255
                };
            }
        }
        let data = r.flag()?;
        seg.flags.set_segmentation_update_data(data as u32);
        if data {
            seg.flags.set_segmentation_abs_or_delta_update(r.u(1)?);
            for i in 0..8 {
                seg.FeatureEnabled[i] = 0;
                for j in 0..4 {
                    let enabled = r.flag()?;
                    seg.FeatureEnabled[i] |= (enabled as u8) << j;
                    seg.FeatureData[i][j] = if !enabled {
                        0
                    } else if j < 2 {
                        signed(&mut r, [8, 6][j])? as i16
                    } else {
                        r.u([2, 0][j - 2])? as i16
                    };
                }
            }
        }
    }
    let sb_cols = h.width.div_ceil(64);
    let mut min = 0u8;
    while (64u32 << min) < sb_cols {
        min += 1;
    }
    let mut max = 1u8;
    while (sb_cols >> max) >= 4 {
        max += 1;
    }
    max -= 1;
    let mut col = min;
    while col < max && r.flag()? {
        col += 1;
    }
    h.data.tile_cols_log2 = col;
    h.data.tile_rows_log2 = r.u(1)? as u8;
    if h.data.tile_rows_log2 != 0 {
        h.data.tile_rows_log2 += r.u(1)? as u8;
    }
    h.compressed_bytes = r.u(16)?;
    while !r.position().is_multiple_of(8) {
        if r.flag()? {
            return Err(invalid("VP9 trailing alignment"));
        }
    }
    h.header_bytes = (r.position() / 8) as u32;
    if h.compressed_bytes == 0
        || h.header_bytes as usize + h.compressed_bytes as usize >= bytes.len()
    {
        return Err(invalid("VP9 compressed header or tiles truncated"));
    }
    Ok(h)
}
