//! Owned frame-header syntax and borrowing native views.
use crate::{data, sequence::Sequence};
use ash::vk::native as n;
use std::sync::Arc;
#[derive(Clone, Debug, Default)]
pub struct Tiles {
    pub data: data::TileData,
    pub cols: Vec<u16>,
    pub rows: Vec<u16>,
    pub widths: Vec<u16>,
    pub heights: Vec<u16>,
    pub col_log: u8,
    pub row_log: u8,
}
#[derive(Clone, Debug)]
pub struct Header {
    pub data: data::PictureData,
    pub tiles: Tiles,
    pub quant: n::StdVideoAV1Quantization,
    pub segmentation: n::StdVideoAV1Segmentation,
    pub filter: n::StdVideoAV1LoopFilter,
    pub cdef: n::StdVideoAV1CDEF,
    pub restoration: n::StdVideoAV1LoopRestoration,
    pub motion: n::StdVideoAV1GlobalMotion,
    pub grain: n::StdVideoAV1FilmGrain,
    pub spatial: u8,
    pub width: u32,
    pub height: u32,
    pub upscaled: u32,
    pub render: [u32; 2],
    pub refs: [u8; 7],
    pub show: bool,
    pub showable: bool,
    pub show_existing: Option<u8>,
    pub header_bits: usize,
    pub coded_lossless: bool,
    pub all_lossless: bool,
}
impl Default for Header {
    fn default() -> Self {
        let mut filter = data::filter();
        filter.loop_filter_ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        let mut motion = data::global_motion();
        motion.gm_params = [[0, 0, 1 << 16, 0, 0, 1 << 16]; 8];
        let data = data::PictureData {
            primary_ref_frame: 7,
            ..Default::default()
        };
        Self {
            data,
            tiles: Tiles::default(),
            quant: data::quantization(),
            segmentation: data::segmentation(),
            filter,
            cdef: data::cdef(),
            restoration: data::restoration(),
            motion,
            grain: data::grain(),
            spatial: 0,
            width: 0,
            height: 0,
            upscaled: 0,
            render: [0; 2],
            refs: [0; 7],
            show: false,
            showable: false,
            show_existing: None,
            header_bits: 0,
            coded_lossless: false,
            all_lossless: false,
        }
    }
}
impl Header {
    pub fn quantizer(&self, depth: u8) -> Option<rpv_core::Quantizer> {
        rpv_core::Quantizer::indexed(rpv_core::QuantizerCodec::Av1, self.quant.base_q_idx, depth)
    }

    pub fn with_std<T>(&self, f: impl FnOnce(&n::StdVideoDecodeAV1PictureInfo) -> T) -> T {
        let mut t = self.tiles.data.native();
        t.pMiColStarts = self.tiles.cols.as_ptr();
        t.pMiRowStarts = self.tiles.rows.as_ptr();
        t.pWidthInSbsMinus1 = self.tiles.widths.as_ptr();
        t.pHeightInSbsMinus1 = self.tiles.heights.as_ptr();
        let mut p = self.data.native();
        p.pTileInfo = &t;
        p.pQuantization = &self.quant;
        p.pSegmentation = &self.segmentation;
        p.pLoopFilter = &self.filter;
        p.pCDEF = &self.cdef;
        p.pLoopRestoration = &self.restoration;
        p.pGlobalMotion = &self.motion;
        p.pFilmGrain = &self.grain;
        f(&p)
    }
}
#[derive(Clone, Debug)]
pub struct Reference {
    pub slot: u8,
    pub header: Arc<Header>,
    pub valid: bool,
}

pub(crate) fn relative(a: u8, b: u8, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1 << (bits - 1);
    (diff & (m - 1)) - (diff & m)
}
fn reference(refs: &[Option<Reference>; 8], idx: u8) -> HeaderResult<&Reference> {
    refs.get(idx as usize)
        .and_then(Option::as_ref)
        .filter(|v| v.valid)
        .ok_or(HeaderError::MissingReference)
}
fn short_refs(
    h: &mut Header,
    s: &Sequence,
    refs: &[Option<Reference>; 8],
    last: u8,
    gold: u8,
) -> HeaderResult<()> {
    reference(refs, last)?;
    reference(refs, gold)?;
    let cur = 1 << (s.order_bits - 1);
    let hints: [i32; 8] = std::array::from_fn(|i| {
        cur + relative(
            refs[i].as_ref().map_or(0, |v| v.header.data.OrderHint),
            h.data.OrderHint,
            s.order_bits,
        )
    });
    if hints[last as usize] >= cur || hints[gold as usize] >= cur {
        return Err(invalid("AV1 short reference hints are not forward"));
    }
    let mut used = [false; 8];
    used[last as usize] = true;
    used[gold as usize] = true;
    let mut selected = [255; 7];
    selected[0] = last;
    selected[3] = gold;
    if let Some(i) = (0..8)
        .filter(|&i| !used[i] && hints[i] >= cur)
        .max_by_key(|&i| hints[i])
    {
        selected[6] = i as u8;
        used[i] = true;
    }
    for slot in [4, 5] {
        if let Some(i) = (0..8)
            .filter(|&i| !used[i] && hints[i] >= cur)
            .min_by_key(|&i| hints[i])
        {
            selected[slot] = i as u8;
            used[i] = true;
        }
    }
    for slot in [1, 2, 4, 5, 6] {
        if selected[slot] == 255
            && let Some(i) = (0..8)
                .filter(|&i| !used[i] && hints[i] < cur)
                .max_by_key(|&i| hints[i])
        {
            selected[slot] = i as u8;
            used[i] = true;
        }
    }
    let earliest = (0..8).min_by_key(|&i| hints[i]).unwrap();
    for v in &mut selected {
        if *v == 255 {
            *v = earliest as u8;
        }
    }
    h.refs = selected;
    Ok(())
}
fn superres(
    r: &mut rpv_core::bits::BitReader<'_>,
    s: &Sequence,
    h: &mut Header,
) -> HeaderResult<()> {
    let enabled = s.data.flags.enable_superres() != 0 && r.flag()?;
    h.data.flags.set_use_superres(enabled as u32);
    let denom = if enabled {
        h.data.coded_denom = r.u(3)? as u8;
        h.data.coded_denom as u32 + 9
    } else {
        8
    };
    h.width = (h.upscaled * 8 + denom / 2) / denom;
    Ok(())
}
fn size(r: &mut rpv_core::bits::BitReader<'_>, s: &Sequence, h: &mut Header) -> HeaderResult<()> {
    if h.data.flags.frame_size_override_flag() != 0 {
        h.upscaled = r.u(s.data.frame_width_bits_minus_1 as u32 + 1)? + 1;
        h.height = r.u(s.data.frame_height_bits_minus_1 as u32 + 1)? + 1;
    } else {
        h.upscaled = s.width;
        h.height = s.height;
    }
    superres(r, s, h)
}
fn render(r: &mut rpv_core::bits::BitReader<'_>, h: &mut Header) -> HeaderResult<()> {
    let different = r.flag()?;
    h.data
        .flags
        .set_render_and_frame_size_different(different as u32);
    h.render = if different {
        [r.u(16)? + 1, r.u(16)? + 1]
    } else {
        [h.upscaled, h.height]
    };
    Ok(())
}
fn skip_mode(
    r: &mut rpv_core::bits::BitReader<'_>,
    s: &Sequence,
    h: &mut Header,
    refs: &[Option<Reference>; 8],
) -> HeaderResult<()> {
    if h.data.frame_type == 0
        || h.data.frame_type == 2
        || h.data.flags.reference_select() == 0
        || s.order_bits == 0
    {
        return Ok(());
    }
    let hints: [u8; 7] = std::array::from_fn(|i| {
        refs[h.refs[i] as usize]
            .as_ref()
            .map_or(0, |v| v.header.data.OrderHint)
    });
    let forward = (0..7)
        .filter(|&i| relative(hints[i], h.data.OrderHint, s.order_bits) < 0)
        .min_by_key(|&i| -relative(hints[i], h.data.OrderHint, s.order_bits));
    if let Some(a) = forward {
        let backward = (0..7)
            .filter(|&i| relative(hints[i], h.data.OrderHint, s.order_bits) > 0)
            .min_by_key(|&i| relative(hints[i], h.data.OrderHint, s.order_bits));
        let other = backward.or_else(|| {
            (0..7)
                .filter(|&i| relative(hints[i], hints[a], s.order_bits) < 0)
                .min_by_key(|&i| -relative(hints[i], hints[a], s.order_bits))
        });
        if let Some(b) = other {
            h.data.SkipModeFrame = [a.min(b) as u8 + 1, a.max(b) as u8 + 1];
            h.data.flags.set_skip_mode_present(r.u(1)?);
        }
    }
    Ok(())
}
fn parse_inner(
    payload: &[u8],
    s: &Sequence,
    refs: &mut [Option<Reference>; 8],
    temporal: u8,
    spatial: u8,
    refresh: &mut u8,
) -> HeaderResult<Header> {
    use rpv_core::bits::BitReader;
    let mut r = BitReader::new(payload);
    let mut h = Header {
        spatial,
        ..Default::default()
    };
    let reduced = s.data.flags.reduced_still_picture_header() != 0;
    let ids = s.data.flags.frame_id_numbers_present_flag() != 0;
    let id_bits = s.data.additional_frame_id_length_minus_1 as u32
        + s.data.delta_frame_id_length_minus_2 as u32
        + 3;
    let presentation = |r: &mut BitReader<'_>| -> HeaderResult<()> {
        if let Some(m) = &s.model
            && s.timing
                .as_ref()
                .is_none_or(|t| t.flags.equal_picture_interval() == 0)
        {
            r.u(m.presentation_bits as u32)?;
        }
        Ok(())
    };
    if !reduced && r.flag()? {
        let idx = r.u(3)? as u8;
        presentation(&mut r)?;
        let display_id = if ids { Some(r.u(id_bits)?) } else { None };
        let source = reference(refs, idx)?;
        if !source.header.showable
            || display_id.is_some_and(|v| v != source.header.data.current_frame_id)
        {
            return Err(invalid(
                "AV1 existing frame is not showable or has wrong ID",
            ));
        }
        h = (*source.header).clone();
        h.show_existing = Some(idx);
        h.spatial = spatial;
        h.show = true;
        h.showable = false;
        h.data.refresh_frame_flags = if h.data.frame_type == 0 { 255 } else { 0 };
        h.header_bits = r.position();
        return Ok(h);
    }

    let resilient = if reduced {
        h.show = true;
        true
    } else {
        h.data.frame_type = r.u(2)?;
        h.show = r.flag()?;
        if h.show {
            presentation(&mut r)?;
        }
        h.showable = if h.show {
            h.data.frame_type != 0
        } else {
            r.flag()?
        };
        h.data.frame_type == 3 || (h.data.frame_type == 0 && h.show) || r.flag()?
    };
    let intra = matches!(h.data.frame_type, 0 | 2);
    if h.data.frame_type == 0 && h.show {
        for v in refs.iter_mut().flatten() {
            v.valid = false;
        }
    }
    h.data.flags.set_error_resilient_mode(resilient as u32);
    h.data.flags.set_disable_cdf_update(r.u(1)?);
    let screen = if s.data.seq_force_screen_content_tools == 2 {
        r.flag()?
    } else {
        s.data.seq_force_screen_content_tools != 0
    };
    h.data.flags.set_allow_screen_content_tools(screen as u32);
    let integer = if screen {
        if s.data.seq_force_integer_mv == 2 {
            r.flag()?
        } else {
            s.data.seq_force_integer_mv != 0
        }
    } else {
        false
    };
    h.data.flags.set_force_integer_mv((intra || integer) as u32);
    if ids {
        h.data.current_frame_id = r.u(id_bits)?;
        let current = h.data.current_frame_id;
        let difference = 1u32 << (s.data.delta_frame_id_length_minus_2 + 2);
        for v in refs.iter_mut().flatten() {
            let old = v.header.data.current_frame_id;
            let invalid = if current > difference {
                old > current || old < current - difference
            } else {
                old > current && old < (1 << id_bits) + current - difference
            };
            if invalid {
                v.valid = false;
            }
        }
    }
    let override_size = h.data.frame_type == 3 || (!reduced && r.flag()?);
    h.data
        .flags
        .set_frame_size_override_flag(override_size as u32);
    h.data.OrderHint = r.u(s.order_bits as u32)? as u8;
    h.data.primary_ref_frame = if intra || resilient { 7 } else { r.u(3)? as u8 };
    if let Some(m) = &s.model {
        let present = r.flag()?;
        h.data
            .flags
            .set_buffer_removal_time_present_flag(present as u32);
        if present {
            for op in &s.ops {
                if op.model
                    && (op.idc == 0
                        || (op.idc & (1 << temporal) != 0 && op.idc & (1 << (spatial + 8)) != 0))
                {
                    r.u(m.removal_bits as u32)?;
                }
            }
        }
    }
    h.data.refresh_frame_flags = if h.data.frame_type == 3 || (h.data.frame_type == 0 && h.show) {
        255
    } else {
        r.u(8)? as u8
    };
    *refresh = h.data.refresh_frame_flags;
    if (!intra || h.data.refresh_frame_flags != 255) && resilient && s.order_bits != 0 {
        for v in refs.iter_mut() {
            let hint = r.u(s.order_bits as u32)? as u8;
            if let Some(v) = v
                && v.header.data.OrderHint != hint
            {
                v.valid = false;
            }
        }
    }
    if intra {
        size(&mut r, s, &mut h)?;
        render(&mut r, &mut h)?;
        if screen && h.upscaled == h.width {
            h.data.flags.set_allow_intrabc(r.u(1)?);
        }
    } else {
        let short = s.order_bits != 0 && r.flag()?;
        h.data.flags.set_frame_refs_short_signaling(short as u32);
        if short {
            let last = r.u(3)? as u8;
            let gold = r.u(3)? as u8;
            short_refs(&mut h, s, refs, last, gold)?;
        }
        for i in 0..7 {
            if !short {
                h.refs[i] = r.u(3)? as u8;
            }
            let source = reference(refs, h.refs[i])?;
            if ids {
                let delta = r.u(s.data.delta_frame_id_length_minus_2 as u32 + 2)? + 1;
                let expected = (h.data.current_frame_id + (1 << id_bits) - delta) % (1 << id_bits);
                h.data.expectedFrameId[i + 1] = expected;
                if expected != source.header.data.current_frame_id {
                    return Err(HeaderError::MissingReference);
                }
            }
        }
        let mut found = false;
        if override_size && !resilient {
            for i in 0..7 {
                if r.flag()? {
                    let source = reference(refs, h.refs[i])?;
                    h.upscaled = source.header.upscaled;
                    h.height = source.header.height;
                    h.render = source.header.render;
                    superres(&mut r, s, &mut h)?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            size(&mut r, s, &mut h)?;
            render(&mut r, &mut h)?;
        }
        reference_sizes(&h, refs)?;
        if h.data.flags.force_integer_mv() == 0 {
            h.data.flags.set_allow_high_precision_mv(r.u(1)?);
        }
        let switchable = r.flag()?;
        h.data.flags.set_is_filter_switchable(switchable as u32);
        h.data.interpolation_filter = if switchable { 4 } else { r.u(2)? };
        h.data.flags.set_is_motion_mode_switchable(r.u(1)?);
        if !resilient && s.data.flags.enable_ref_frame_mvs() != 0 {
            h.data.flags.set_use_ref_frame_mvs(r.u(1)?);
        }
        for i in 0..7 {
            h.data.OrderHints[i + 1] = reference(refs, h.refs[i])?.header.data.OrderHint;
        }
    }
    if h.width == 0 || h.height == 0 || h.upscaled > s.width || h.height > s.height {
        return Err(invalid("AV1 frame dimensions exceed sequence"));
    }
    h.data.flags.set_disable_frame_end_update_cdf(
        if reduced || h.data.flags.disable_cdf_update() != 0 {
            1
        } else {
            r.u(1)?
        },
    );
    let previous = if h.data.primary_ref_frame == 7 {
        crate::data::global_motion()
    } else {
        let source = reference(refs, h.refs[h.data.primary_ref_frame as usize])?;
        h.filter = source.header.filter;
        h.segmentation = source.header.segmentation;
        source.header.motion
    };
    // The identity matrix is the past-independent global-motion prediction.
    let previous = if h.data.primary_ref_frame == 7 {
        h.motion
    } else {
        previous
    };
    crate::tiles::parse(&mut r, s, &mut h)?;
    crate::parameters::quantization(&mut r, s, &mut h)?;
    crate::parameters::segmentation(&mut r, &mut h)?;
    crate::parameters::deltas_and_filters(&mut r, s, &mut h)?;
    if !intra {
        h.data.flags.set_reference_select(r.u(1)?);
    }
    skip_mode(&mut r, s, &mut h, refs)?;
    if !intra && !resilient && s.data.flags.enable_warped_motion() != 0 {
        h.data.flags.set_allow_warped_motion(r.u(1)?);
    }
    h.data.flags.set_reduced_tx_set(r.u(1)?);
    crate::parameters::motion(&mut r, &mut h, &previous)?;
    crate::parameters::grain(&mut r, s, &mut h, refs)?;
    h.header_bits = r.position();
    Ok(h)
}

fn reference_sizes(h: &Header, refs: &[Option<Reference>; 8]) -> HeaderResult<()> {
    for &idx in &h.refs {
        let source = reference(refs, idx)?;
        let old = &source.header;
        if u64::from(h.width) * 2 < u64::from(old.upscaled)
            || u64::from(h.width) > 16 * u64::from(old.upscaled)
            || u64::from(h.height) * 2 < u64::from(old.height)
            || u64::from(h.height) > 16 * u64::from(old.height)
        {
            return Err(invalid("AV1 reference scaling limits"));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum HeaderError {
    Core(rpv_core::Error),
    MissingReference,
}
pub(crate) type HeaderResult<T> = std::result::Result<T, HeaderError>;
impl From<rpv_core::Error> for HeaderError {
    fn from(e: rpv_core::Error) -> Self {
        Self::Core(e)
    }
}
pub(crate) fn invalid(s: &str) -> HeaderError {
    HeaderError::Core(crate::sequence::invalid(s))
}
impl HeaderError {
    fn core(self) -> rpv_core::Error {
        match self {
            Self::Core(e) => e,
            Self::MissingReference => crate::sequence::invalid("AV1 reference absent or invalid"),
        }
    }
}
pub fn parse(
    payload: &[u8],
    s: &Sequence,
    refs: &mut [Option<Reference>; 8],
    temporal: u8,
    spatial: u8,
) -> rpv_core::Result<Header> {
    parse_inner(payload, s, refs, temporal, spatial, &mut 0).map_err(HeaderError::core)
}
pub(crate) fn parse_recovering(
    payload: &[u8],
    s: &Sequence,
    refs: &mut [Option<Reference>; 8],
    temporal: u8,
    spatial: u8,
) -> rpv_core::Result<(Option<Header>, u8)> {
    let mut refresh = 0;
    match parse_inner(payload, s, refs, temporal, spatial, &mut refresh) {
        Ok(h) => Ok((Some(h), 0)),
        Err(HeaderError::MissingReference) => Ok((None, refresh)),
        Err(e) => Err(e.core()),
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;
    #[test]
    fn each_inter_reference_must_fit_the_two_to_sixteen_scaling_range() {
        let h = Header {
            width: 320,
            height: 180,
            upscaled: 320,
            refs: [0, 1, 2, 3, 4, 5, 6],
            ..Default::default()
        };
        let refs = std::array::from_fn(|_| {
            Some(Reference {
                slot: 0,
                header: Arc::new(h.clone()),
                valid: true,
            })
        });
        assert!(reference_sizes(&h, &refs).is_ok());
        for (w, y) in [(641, 180), (19, 180), (320, 361), (320, 11)] {
            let mut bad = refs.clone();
            let r = bad[6].as_mut().unwrap();
            let header = Arc::make_mut(&mut r.header);
            header.upscaled = w;
            header.height = y;
            assert!(
                reference_sizes(&h, &bad).is_err(),
                "accepted reference {w}x{y}"
            );
        }
        for (w, y) in [(640, 360), (20, 12)] {
            let mut valid = refs.clone();
            let header = Arc::make_mut(&mut valid[6].as_mut().unwrap().header);
            header.upscaled = w;
            header.height = y;
            assert!(reference_sizes(&h, &valid).is_ok());
        }
    }
}
