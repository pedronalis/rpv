//! Validated production geometry and bounded texture allocation plan (no Vulkan calls).
use crate::{Error, Result};
use rpv_image::{ColorSpec, Filter, Target, ToneDomain, ToneMap};
pub const BUDGET: u64 = 256 * 1024 * 1024;
/// The ceiling of a plan with the 2x network: its 3840x2160 picture from a 1080-line source
/// (1088 coded lines), reduced to 1440 lines on a canvas up to 3440 wide, needs up to 389 MiB.
/// A device that cannot allocate it fails the pipeline build, and the player then takes the 1x
/// network (`build_settled` in the player).
pub const NEURAL_2X_BUDGET: u64 = 400 * 1024 * 1024;
/// The ceiling of a plan with these settings. The 2x network gets `NEURAL_2X_BUDGET` on sources
/// above 800 lines or on large canvases (> 1440 lines, e.g. 720p 2x on 4K displays).
pub fn budget_for(settings: &Settings) -> u64 {
    if (settings.neural
        && settings.edge
        && (settings.source.visible[1] > 800 || settings.canvas[1] > 1440))
        || (settings.source.subsampling != [1, 1]
            && restore_bytes(settings) != 0
            && (settings.source.extent[0] > 2048 || settings.source.extent[1] > 1200))
    {
        NEURAL_2X_BUDGET
    } else {
        BUDGET
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packing {
    Planar,
    Nv12,
    P010,
    Gbr,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub extent: [u32; 2],
    pub crop: [u32; 2],
    pub visible: [u32; 2],
    pub subsampling: [u8; 2],
    pub packing: Packing,
    pub depth: u8,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub source: Source,
    pub output: [u32; 2],
    pub canvas: [u32; 2],
    pub origin: [u32; 2],
    pub color: ColorSpec,
    pub target: Target,
    pub source_peak_nits: f64,
    pub filter: Filter,
    pub tone: ToneMap,
    pub tone_domain: ToneDomain,
    pub antiring: f32,
    pub dither: bool,
    /// Legacy parameter carrier; production uses enabled and restore defaults.
    pub deband: rpv_image::noise::Deband,
    /// Content-adaptive 8x8 luma and 4x4 chroma block-boundary deblocking, independent of slice QP.
    pub deblock: bool,
    pub clean: bool,
    /// Stroke-contour cleanup on the luma plane; its grain-model limit is per frame.
    pub dering: bool,
    /// Light noise reducer on the luma plane, after cleanup and contour, before deband.
    pub denoise: bool,
    /// Grain guard after the luma stages: the file's own flat-area texture is kept. The
    /// per-file floor it needs is frame data, not a setting.
    pub guard: bool,
    /// Edge-directed 2x luma enlargement before the scaler (4:2:0 SDR sources, with or without
    /// the guided chroma; `Plan::new` refuses anything else). The scaler then reads a 2x source.
    pub edge: bool,
    /// A neural network replaces cleanup and contour inside the restore stage (4:2:0 8/10-bit
    /// sources). With `edge` as well it is the 2x network: it takes the edge stage's place (the
    /// enlarged geometry, the grain at the enlarged size) and the restore stage does not run.
    /// The network itself is attached to the pipeline.
    pub neural: bool,
    pub chroma_guided: bool,
    pub measure_peak: bool,
    pub linear_fp16: bool,
    pub soft_gamut: bool,
}
impl Settings {
    /// The guided chroma is set and the source can have it; a picture turns it on.
    pub(crate) fn guides_chroma(&self) -> bool {
        let s = &self.source;
        self.chroma_guided
            && s.subsampling == [1, 1]
            && matches!(s.depth, 8 | 10 | 12)
            && s.packing != Packing::Gbr
    }
}
#[derive(Debug)]
pub struct Plan {
    pub(crate) settings: Settings,
    pub(crate) float_extents: Vec<[u32; 2]>,
    pub(crate) linear_index: usize,
    pub(crate) nominal_bytes: u64,
    pub(crate) parameter_words: Vec<Vec<u32>>,
    pub(crate) chroma_x: rpv_image::filter::Weights,
    pub(crate) chroma_y: rpv_image::filter::Weights,
    pub(crate) scale_x: rpv_image::filter::Weights,
    pub(crate) scale_y: rpv_image::filter::Weights,
    /// One 2D polar pass replaces both separable RGB passes (upscale on both axes).
    pub(crate) polar_scale: bool,
    /// 4:2:0 chroma is reconstructed with the same polar kernel.
    pub(crate) polar_chroma: bool,
    /// Light domain of the polar RGB pass (linear when there is none).
    pub(crate) scale_domain: rpv_image::filter::Domain,
    /// IPT matrices of the tone stage (ToneDomain::Ipt only).
    pub(crate) ipt: Option<rpv_image::tone::Ipt>,
    /// Size of the picture the scaler reads: the visible source, doubled by the edge stage.
    pub(crate) scaler_source: [u32; 2],
}
/// The separable filter that takes `src` samples to `dst`.
fn scale_filter(filter: Filter, src: u32, dst: u32) -> Filter {
    if dst < src {
        Filter::Lanczos3
    } else {
        filter.separable()
    }
}
/// Words of a [`filter_table`] of the scaler from `src` to `dst` samples, whatever its offset.
fn scale_room(filter: Filter, src: u32, dst: u32) -> Result<usize> {
    let taps = rpv_image::filter::taps_bound(scale_filter(filter, src, dst), src, dst)
        .map_err(|_| Error::Invalid("production filter"))?;
    Ok(2 * (8 + 4 * dst as usize + 2 * taps * dst as usize))
}
impl Plan {
    pub(crate) fn fuses_peak_histogram(&self) -> bool {
        fuses_peak_histogram(&self.settings)
    }
    /// Builds the separable scaler parameter table (and paired FP32 residual table) directly
    /// into caller-owned scratch buffers with zero per-row heap allocations.
    pub(crate) fn write_scale_table(
        &self,
        axis: usize,
        shift: f64,
        table: &mut Vec<u32>,
        low: &mut Vec<u32>,
    ) -> Result<()> {
        let src = self.scaler_source[axis];
        let dst = self.settings.output[axis];
        let antiring = self.settings.antiring;
        if dst == 0 || dst > 32768 || !(0.0..=1.0).contains(&antiring) {
            return Err(Error::Invalid("filter table dimensions"));
        }
        let header_len = 8 + 4 * dst as usize;
        table.clear();
        table.resize(header_len, 0);
        low.clear();
        low.resize(header_len, 0);
        let mut idx = 0usize;
        let mut block_min = u32::MAX;
        let mut block_max = 0u32;
        let mut antiring_enabled = false;
        let mut valid_err: Option<Error> = None;
        let ar = rpv_image::filter::for_each_row(
            scale_filter(self.settings.filter, src, dst),
            src,
            dst,
            shift,
            |taps, central| {
                if valid_err.is_some() {
                    return;
                }
                if taps.is_empty()
                    || central.iter().any(|&i| i >= src)
                    || taps.iter().any(|t| {
                        t.index >= src || !t.weight.is_finite() || !(t.weight as f32).is_finite()
                    })
                {
                    valid_err = Some(Error::Invalid("filter indices/weights"));
                    return;
                }
                let start = table.len() as u32;
                let h = 8 + idx * 4;
                table[h..h + 4].copy_from_slice(&[
                    start,
                    taps.len() as u32,
                    central[0],
                    central[1],
                ]);
                block_min = block_min.min(central[0]).min(central[1]);
                block_max = block_max.max(central[0]).max(central[1]);
                for tap in taps {
                    let hi = tap.weight as f32;
                    let lo = (tap.weight - f64::from(hi)) as f32;
                    table.push(tap.index);
                    table.push(hi.to_bits());
                    low.push(0);
                    low.push(lo.to_bits());
                    block_min = block_min.min(tap.index);
                    block_max = block_max.max(tap.index);
                }
                if idx % 16 == 15 || idx + 1 == dst as usize {
                    let block_header = 8 + 4 * ((idx / 16) * 16);
                    low[block_header..block_header + 2].copy_from_slice(&[block_min, block_max]);
                    block_min = u32::MAX;
                    block_max = 0;
                }
                idx += 1;
            },
        )
        .map_err(|_| Error::Invalid("production filter"))?;
        if let Some(err) = valid_err {
            return Err(err);
        }
        antiring_enabled |= ar;
        let low_offset = table.len() as u32;
        table[..8].copy_from_slice(&[
            0,
            dst,
            src,
            dst,
            1,
            0,
            if antiring_enabled {
                antiring.to_bits()
            } else {
                0
            },
            low_offset,
        ]);
        table.extend_from_slice(low);
        Ok(())
    }
    /// The separable scaler's weights with its sampling moved by `shift` input pixels.
    #[cfg(test)]
    pub(crate) fn scale_weights(&self, shift: [f64; 2]) -> Result<[rpv_image::filter::Weights; 2]> {
        let (v, dst) = (self.scaler_source, self.settings.output);
        let axis = |i: usize| {
            rpv_image::filter::weights(
                scale_filter(self.settings.filter, v[i], dst[i]),
                v[i],
                dst[i],
                shift[i],
            )
            .map_err(|_| Error::Invalid("production filter"))
        };
        Ok([axis(0)?, axis(1)?])
    }
    /// Words kept for the separable scaler's table on axis `i`.
    pub(crate) fn scale_room(&self, i: usize) -> Result<usize> {
        scale_room(
            self.settings.filter,
            self.scaler_source[i],
            self.settings.output[i],
        )
    }
    pub fn settings(&self) -> &Settings {
        &self.settings
    }
    pub fn float_extents(&self) -> &[[u32; 2]] {
        &self.float_extents
    }
    pub fn nominal_bytes(&self) -> u64 {
        self.nominal_bytes
    }
    /// The allocation ceiling of this plan ([`budget_for`]).
    pub fn budget(&self) -> u64 {
        budget_for(&self.settings)
    }
    /// Compact source planes: row-padded pairs of Y16 followed by co-sited CbCr16.
    /// No allocation/pass at all when disabled or outside 8/10-bit 4:2:0.
    pub fn restore_bytes(&self) -> u64 {
        restore_bytes(&self.settings)
    }
    pub fn edge(&self) -> bool {
        self.settings.edge
    }
    pub fn neural(&self) -> bool {
        self.settings.neural
    }
    /// The 2x network: the edge stage's geometry with the network's picture in place of its own.
    pub fn neural_2x(&self) -> bool {
        self.settings.neural && self.settings.edge
    }
    /// Extent of the picture the scaler reads (twice the visible source with the edge stage).
    pub fn scaler_source(&self) -> [u32; 2] {
        self.scaler_source
    }
    /// The `restored` buffer: the restore planes, then (edge stage) the 2x luma plane as two
    /// words per source pixel.
    pub fn restored_bytes(&self) -> u64 {
        self.restore_bytes() + edge_plane_bytes(&self.settings)
    }
    pub fn polar_scale(&self) -> bool {
        self.polar_scale
    }
    pub fn polar_chroma(&self) -> bool {
        self.polar_chroma
    }
    pub fn scale_domain(&self) -> rpv_image::filter::Domain {
        self.scale_domain
    }
    pub fn ipt(&self) -> Option<rpv_image::tone::Ipt> {
        self.ipt
    }
    pub fn separable_2d(&self) -> bool {
        !self.polar_scale
            && self.scaler_source[0] != self.settings.output[0]
            && self.scaler_source[1] != self.settings.output[1]
    }
    pub fn fuse_2x_scale_h(&self) -> bool {
        self.neural_2x() && !self.polar_scale && self.scaler_source[0] != self.settings.output[0]
    }
    pub fn linear_fp16(&self) -> bool {
        self.settings.linear_fp16 && (!self.separable_2d() || self.fuse_2x_scale_h())
    }
    pub fn tone_is_clamp(&self) -> bool {
        let by_words = !self.settings.measure_peak
            && !self.settings.soft_gamut
            && self.parameter_words[2][4] == 0
            && self.parameter_words[2][3] == self.parameter_words[2][5];
        debug_assert_eq!(by_words, tone_is_clamp(&self.settings));
        by_words
    }
    pub fn has_margins(&self) -> bool {
        self.settings.origin != [0, 0] || self.settings.output != self.settings.canvas
    }
    pub(crate) fn direct_encode_kind(&self) -> Option<DirectEncodeKind> {
        direct_encode_kind(&self.settings)
    }
    pub fn can_direct_encode(&self) -> bool {
        self.direct_encode_kind().is_some()
    }
    pub fn can_direct_encode_2x(&self) -> bool {
        self.direct_encode_kind() == Some(DirectEncodeKind::Neural2x)
    }

    pub(crate) fn bindings(&self, mode: usize) -> (usize, usize) {
        let horizontal = self.scaler_source[0] != self.settings.output[0];
        let fuse_2x_h = self.fuse_2x_scale_h();
        match mode {
            0 | 8..=17 | 20 | 21 => (0, 0),
            1 => (0, usize::from(self.float_extents.len() > 1)),
            2 => {
                if horizontal && !fuse_2x_h {
                    (1, 0)
                } else {
                    (0, 1)
                }
            }
            3 | 5 | 6 | 7 | 28 => (self.linear_index, self.linear_index),
            19 | 22..=24 => (0, self.float_extents.len()),
            25 => (
                usize::from(horizontal && !fuse_2x_h),
                self.float_extents.len(),
            ),
            26 => (self.linear_index, self.float_extents.len()),
            _ => (self.linear_index, self.float_extents.len()),
        }
    }
    pub fn new(mut settings: Settings, upload_bytes: u64) -> Result<Self> {
        if settings.source.packing == Packing::Gbr && settings.color.matrix == 2 {
            settings.color.matrix = 0;
        }
        let s = settings.source;
        let dst = settings.output;
        for [w, h] in [s.extent, s.visible, dst, settings.canvas] {
            if w == 0 || h == 0 || w > 8192 || h > 8192 {
                return Err(Error::Invalid("production extent"));
            }
        }
        if settings
            .origin
            .iter()
            .zip(dst)
            .zip(settings.canvas)
            .any(|((&offset, len), bound)| offset.checked_add(len).is_none_or(|end| end > bound))
        {
            return Err(Error::Invalid("production viewport"));
        }
        if s.crop
            .iter()
            .zip(s.visible)
            .zip(s.extent)
            .any(|((&crop, len), bound)| crop.checked_add(len).is_none_or(|n| n > bound))
            || s.subsampling.iter().any(|v| *v > 1)
            || ![8, 10, 12].contains(&s.depth)
            || settings.color.bit_depth != s.depth
            || !settings.antiring.is_finite()
            || !(0.0..=1.0).contains(&settings.antiring)
        {
            return Err(Error::Invalid("production source geometry/depth"));
        }
        if matches!(s.packing, Packing::Nv12) && s.depth != 8
            || matches!(s.packing, Packing::P010) && s.depth != 10
            || matches!(s.packing, Packing::Nv12 | Packing::P010) && s.subsampling != [1, 1]
            || matches!(s.packing, Packing::Gbr)
                && (s.subsampling != [0, 0] || settings.color.matrix != 0)
        {
            return Err(Error::Invalid("production packing"));
        }
        if settings.measure_peak && settings.target.black_nits >= 1.0 {
            return Err(Error::Invalid(
                "dynamic peak requires target black below the 1nit measurement floor",
            ));
        }
        if settings.edge
            && !settings.neural
            && (s.subsampling != [1, 1]
                || !matches!(s.depth, 8 | 10 | 12)
                || s.packing == Packing::Gbr
                || matches!(settings.color.transfer, 16 | 18))
        {
            return Err(Error::Invalid("edge stage source"));
        }
        if settings.neural
            && (!matches!(s.subsampling, [1, 1] | [1, 0] | [0, 0])
                || !matches!(s.depth, 8 | 10 | 12)
                || s.packing == Packing::Gbr
                || matches!(settings.color.transfer, 16 | 18))
        {
            return Err(Error::Invalid("neural stage source"));
        }
        // What the scaler sees: with the edge stage the visible source is twice as large.
        let v = if settings.edge {
            s.visible.map(|n| n * 2)
        } else {
            s.visible
        };
        if v.iter().any(|&n| n > 8192) {
            return Err(Error::Invalid("edge stage extent"));
        }
        let transform = rpv_image::color::Transform::new(settings.color, settings.target)
            .map_err(|_| Error::Invalid("production color"))?;
        let curve =
            rpv_image::tone::Curve::new(settings.tone, settings.source_peak_nits, settings.target)
                .map_err(|_| Error::Invalid("production tone"))?;
        let parameter_words = vec![
            crate::Job::ycbcr(&[[0.0; 3]], settings.color)?.params,
            crate::Job::color(&[[0.0; 3]], &transform, false)?.params,
            crate::Job::tone(&[0.0], &curve)?.params,
            crate::Job::color(&[[0.0; 3]], &transform, true)?.params,
        ];
        let weights = |filter, n, target, offset| {
            rpv_image::filter::weights(filter, n, target, offset)
                .map_err(|_| Error::Invalid("production filter"))
        };
        let filter = |src, dst| scale_filter(settings.filter, src, dst);
        let scale_x = weights(filter(v[0], dst[0]), v[0], dst[0], 0.0)?;
        let scale_y = weights(filter(v[1], dst[1]), v[1], dst[1], 0.0)?;
        let location = settings
            .color
            .chroma_location
            .ok_or(Error::Invalid("explicit chroma location required"))?;
        let chroma_x = rpv_image::filter::chroma_weights(
            settings.filter.separable(),
            s.extent[0],
            s.subsampling[0],
            location,
            rpv_image::filter::Axis::Horizontal,
        )
        .map_err(|_| Error::Invalid("production chroma"))?;
        let chroma_y = rpv_image::filter::chroma_weights(
            settings.filter.separable(),
            s.extent[1],
            s.subsampling[1],
            location,
            rpv_image::filter::Axis::Vertical,
        )
        .map_err(|_| Error::Invalid("production chroma"))?;
        validate_chroma_tiles(&chroma_y)?;
        let horizontal = v[0] != dst[0];
        let vertical = v[1] != dst[1];
        let polar = settings.filter == Filter::PolarCubic;
        let polar_scale = polar && (horizontal || vertical) && dst[0] >= v[0] && dst[1] >= v[1];
        let polar_chroma = polar && s.subsampling == [1, 1];
        // Polar upscaling encodes the source primaries' signal as mpv
        // (--sigmoid-upscaling=no): SDR gamma 1/2.4, HDR PQ; separable stays linear.
        let scale_domain = if !polar_scale {
            rpv_image::filter::Domain::Linear
        } else if matches!(settings.color.transfer, 16 | 18) {
            rpv_image::filter::Domain::Pq
        } else {
            rpv_image::filter::Domain::Gamma {
                white: transform.reference().sdr_white_nits,
            }
        };
        let ipt = match settings.tone_domain {
            ToneDomain::Channel => None,
            ToneDomain::Ipt => Some(
                rpv_image::tone::Ipt::new(settings.target.primaries)
                    .map_err(|_| Error::Invalid("production tone"))?,
            ),
        };
        let fuse_2x_h = settings.neural && settings.edge && !polar_scale && horizontal;
        let mut float_extents = vec![if fuse_2x_h {
            if vertical { [dst[0], v[1]] } else { dst }
        } else if polar_scale {
            v
        } else if horizontal && vertical {
            [v[0].max(dst[0]), v[1].max(dst[1])]
        } else {
            v
        }];
        let linear_index = if fuse_2x_h {
            if vertical {
                float_extents.push(dst);
                1
            } else {
                0
            }
        } else if polar_scale {
            float_extents.push(dst);
            1
        } else if horizontal {
            float_extents.push([dst[0], v[1]]);
            if vertical { 0 } else { 1 }
        } else if vertical {
            float_extents.push(dst);
            1
        } else {
            0
        };
        for (axis, bound) in float_extents[linear_index].iter_mut().zip(settings.canvas) {
            *axis = (*axis).max(bound);
        }
        let separable_2d = !polar_scale && horizontal && vertical;
        let linear_fp16 = settings.linear_fp16 && (!separable_2d || fuse_2x_h);
        let float_bytes: u64 = float_extents
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let bpp = if i == linear_index && linear_fp16 {
                    8
                } else {
                    16
                };
                u64::from(e[0]) * u64::from(e[1]) * bpp
            })
            .sum();
        let output_bytes = u64::from(settings.canvas[0])
            * u64::from(settings.canvas[1])
            * if settings.target.bit_depth <= 8 { 4 } else { 8 };
        let table_bytes: [usize; 4] = [&chroma_x, &chroma_y, &scale_x, &scale_y]
            .map(|w| w.rows.len() * 16 + w.rows.iter().map(|r| r.taps.len() * 8).sum::<usize>());
        // The scaler's tables keep room for the camera lock's offsets (`Plan::scale_weights`).
        let table_bytes = [
            table_bytes[0],
            table_bytes[1],
            scale_room(settings.filter, v[0], dst[0])? * 2,
            scale_room(settings.filter, v[1], dst[1])? * 2,
        ];
        let pq_bytes = if needs_pq_table(&settings) {
            crate::transfer_table::BYTES
        } else {
            0
        };
        let parameter_bytes = crate::production::parameter_count(s.extent) * 4
            + 256 * 4
            + 64 * 4
            + 2 * (4 * 8 * 4 + table_bytes.iter().sum::<usize>())
            + pq_bytes
            + crate::transfer_table::power_bytes(settings.color.transfer)
            + (rpv_image::filter::POLAR_INTERVALS + 1) * 4;
        // A network runs in slices: the pipeline keeps the finished output in a hold buffer of
        // its own and a second upload for the frame ahead (`Pipeline::enable_slicing`).
        let slicing_bytes = if settings.neural {
            let scale = if settings.edge { 2 } else { 1 };
            16 * u64::from(s.extent[0]) * u64::from(s.extent[1]) * scale * scale
                + upload_bytes
                + 960
        } else {
            0
        };
        let nominal_bytes = float_bytes
            .checked_add(output_bytes)
            .and_then(|v| v.checked_add(upload_bytes))
            .and_then(|v| v.checked_add(slicing_bytes))
            .and_then(|v| {
                let scratch = float_extents.get(1).map_or(0, |e| {
                    let bpp = if linear_index == 1 && linear_fp16 {
                        8
                    } else {
                        16
                    };
                    u64::from(e[0]) * u64::from(e[1]) * bpp
                });
                let restored = restore_bytes(&settings) + edge_plane_bytes(&settings);
                v.checked_add(if scratch >= restored { 0 } else { restored })
            })
            .and_then(|v| v.checked_add(parameter_bytes as u64))
            .ok_or(Error::Invalid("production byte overflow"))?;
        if nominal_bytes > budget_for(&settings) {
            return Err(Error::Invalid("production image budget"));
        }
        Ok(Self {
            settings,
            float_extents,
            linear_index,
            nominal_bytes,
            parameter_words,
            chroma_x,
            chroma_y,
            scale_x,
            scale_y,
            polar_scale,
            polar_chroma,
            scale_domain,
            ipt,
            scaler_source: v,
        })
    }
}
pub(crate) fn needs_pq_table(settings: &Settings) -> bool {
    matches!(settings.color.transfer, 16 | 18)
        || !tone_is_clamp(settings)
        || settings.measure_peak
        || settings.target.transfer == rpv_image::OutputTransfer::H273(16)
}

pub(crate) fn fuses_peak_histogram(settings: &Settings) -> bool {
    if !settings.measure_peak {
        return false;
    }
    let seen = if settings.edge {
        settings.source.visible.map(|n| n * 2)
    } else {
        settings.source.visible
    };
    let dst = settings.output;
    let horizontal = seen[0] != dst[0];
    let vertical = seen[1] != dst[1];
    let polar_scale = settings.filter == Filter::PolarCubic
        && (horizontal || vertical)
        && dst[0] >= seen[0]
        && dst[1] >= seen[1];
    let fuse_2x_h = settings.neural && settings.edge && !polar_scale && horizontal;
    polar_scale || vertical || (horizontal && !fuse_2x_h) || !settings.edge
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirectEncodeKind {
    Neural2x,
    Convert,
    Polar,
    ScaleV,
    Tone,
}

pub(crate) fn direct_encode_kind(settings: &Settings) -> Option<DirectEncodeKind> {
    let has_margins = settings.origin != [0, 0] || settings.output != settings.canvas;
    if has_margins
        && settings.target.black_nits != 0.0
        && settings.target.transfer != rpv_image::OutputTransfer::Bt1886
    {
        return None;
    }
    let seen = if settings.edge {
        settings.source.visible.map(|n| n * 2)
    } else {
        settings.source.visible
    };
    let dst = settings.output;
    let horizontal = seen[0] != dst[0];
    let vertical = seen[1] != dst[1];
    let polar_scale = settings.filter == Filter::PolarCubic
        && (horizontal || vertical)
        && dst[0] >= seen[0]
        && dst[1] >= seen[1];
    if !tone_is_clamp(settings) {
        Some(DirectEncodeKind::Tone)
    } else if settings.neural && settings.edge && seen == dst {
        Some(DirectEncodeKind::Neural2x)
    } else if !settings.edge && seen == dst {
        Some(DirectEncodeKind::Convert)
    } else if polar_scale {
        Some(DirectEncodeKind::Polar)
    } else if !polar_scale && vertical {
        Some(DirectEncodeKind::ScaleV)
    } else {
        None
    }
}

/// Output of the edge stage: the 2x2 block of every visible source pixel, two words each.
fn edge_plane_bytes(settings: &Settings) -> u64 {
    if settings.edge && !settings.neural {
        8 * u64::from(settings.source.visible[0]) * u64::from(settings.source.visible[1])
    } else {
        0
    }
}
pub(crate) fn tone_is_clamp(settings: &Settings) -> bool {
    !settings.measure_peak
        && !settings.soft_gamut
        && (settings.target.black_nits as f32).to_bits() == 0
        && (settings.source_peak_nits as f32).to_bits()
            == (settings.source_peak_nits.min(settings.target.peak_nits) as f32).to_bits()
}
pub(crate) fn restore_bytes(settings: &Settings) -> u64 {
    let s = settings.source;
    // The 2x network reads the raw planes and hands a finished picture to the conversion.
    if settings.neural && settings.edge {
        return 0;
    }
    // The network is one stage standing in for deblock, cleanup and contour.
    let (deblock, clean, dering) = if settings.neural {
        (false, true, false)
    } else {
        (settings.deblock, settings.clean, settings.dering)
    };
    if !(settings.deband.enabled || deblock || clean || dering || settings.denoise)
        || !matches!(s.subsampling, [1, 1] | [1, 0] | [0, 0])
        || !matches!(s.depth, 8 | 10 | 12)
        || s.packing == Packing::Gbr
    {
        return 0;
    }
    let [w, h] = s.extent;
    let cw = w.div_ceil(1 << s.subsampling[0]);
    let ch = h.div_ceil(1 << s.subsampling[1]);
    let luma_words = u64::from(w.div_ceil(2)) * u64::from(h);
    let chroma_words = u64::from(cw) * u64::from(ch);
    let regions = if u64::from(deblock)
        + u64::from(clean)
        + u64::from(dering)
        + u64::from(settings.denoise)
        + u64::from(settings.guard && (deblock || clean || dering || settings.denoise))
        + u64::from(settings.deband.enabled)
        >= 2
    {
        2
    } else {
        1
    };
    4 * (luma_words + chroma_words) * regions
}
pub(crate) fn validate_chroma_tiles(weights: &rpv_image::filter::Weights) -> Result<()> {
    if weights.rows.is_empty() {
        return Err(Error::Invalid("empty production chroma tiles"));
    }
    fn indices(row: &rpv_image::filter::Row) -> impl Iterator<Item = u32> + '_ {
        row.taps.iter().map(|t| t.index).chain(row.central)
    }
    for start in 0..weights.rows.len() {
        for end in start..=(start + 15).min(weights.rows.len() - 1) {
            let mut low = u32::MAX;
            let mut high = 0;
            for row in &weights.rows[start..=end] {
                for index in indices(row) {
                    low = low.min(index);
                    high = high.max(index);
                }
            }
            if high >= weights.source_len || high - low >= 32 {
                return Err(Error::Invalid("production chroma tile bound"));
            }
            for row in &weights.rows[start..=end] {
                if row.taps.len() > 16 || indices(row).any(|i| i < low || i > high) {
                    return Err(Error::Invalid("production chroma tile coverage"));
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn filter_table(
    weights: &rpv_image::filter::Weights,
    antiring: f32,
) -> Result<Vec<u32>> {
    let mut table = crate::Job::filter(
        weights,
        &vec![0.0; weights.source_len as usize],
        weights.source_len,
        1,
        rpv_image::filter::Axis::Horizontal,
        antiring,
    )?
    .params;
    let mut low = vec![0; table.len()];
    for (block, rows) in weights.rows.chunks(16).enumerate() {
        let header = 8 + 4 * (block * 16);
        let mut min_index = u32::MAX;
        let mut max_index = 0;
        for (i, row) in rows.iter().enumerate() {
            let start = table[header + 4 * i] as usize;
            min_index = min_index.min(row.central[0]).min(row.central[1]);
            max_index = max_index.max(row.central[0]).max(row.central[1]);
            for (k, tap) in row.taps.iter().enumerate() {
                let at = start + 2 * k + 1;
                low[at] = ((tap.weight - f64::from(f32::from_bits(table[at]))) as f32).to_bits();
                min_index = min_index.min(tap.index);
                max_index = max_index.max(tap.index);
            }
        }
        // The residual plane has no weights in row headers. The 16-sample scaler
        // workgroups read their inclusive bounds at the first header of the block.
        low[header..header + 2].copy_from_slice(&[min_index, max_index]);
    }
    table[7] = table.len() as u32;
    table.extend(low);
    Ok(table)
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn settings(src: [u32; 2], out: [u32; 2]) -> Settings {
        Settings {
            source: Source {
                extent: src,
                crop: [0, 0],
                visible: src,
                subsampling: [1, 1],
                packing: Packing::P010,
                depth: 10,
            },
            output: out,
            canvas: out,
            origin: [0, 0],
            color: rpv_image::metadata::sdr_preset(10),
            target: Target::sdr(203.0),
            source_peak_nits: 203.0,
            filter: Filter::CatmullRom,
            tone: ToneMap::Bt2390,
            tone_domain: ToneDomain::Channel,
            antiring: 1.0,
            dither: false,
            deband: Default::default(),
            deblock: false,
            clean: false,
            dering: false,
            denoise: false,
            guard: false,
            edge: false,
            neural: false,
            chroma_guided: false,
            measure_peak: false,
            linear_fp16: false,
            soft_gamut: false,
        }
    }
    #[test]
    fn shifted_scale_tables_fit_the_room_kept_for_them() {
        // The edge stage doubles the input: 3840 -> 2560 is a 1080p picture on a 1440p screen.
        for (src, dst) in [
            (3840, 2560),
            (3840, 1440),
            (2160, 1440),
            (1920, 2560),
            (96, 128),
        ] {
            for filter in [
                Filter::Bilinear,
                Filter::CatmullRom,
                Filter::Lanczos3,
                Filter::PolarCubic,
            ] {
                let room = scale_room(filter, src, dst).unwrap();
                for shift in [-4.0, -1.75, -0.5, -0.125, 0.0, 0.375, 1.0, 2.5, 4.0] {
                    let w =
                        rpv_image::filter::weights(scale_filter(filter, src, dst), src, dst, shift)
                            .unwrap();
                    let len = filter_table(&w, 1.0).unwrap().len();
                    assert!(
                        len <= room,
                        "{filter:?} {src}->{dst} shift {shift}: {len} > {room}"
                    );
                }
            }
        }
    }
    #[test]
    fn cropped_chroma_locations_cover_interior_rows_of_each_tile() {
        for location in [
            rpv_image::ChromaLocation::Left,
            rpv_image::ChromaLocation::Center,
            rpv_image::ChromaLocation::TopLeft,
            rpv_image::ChromaLocation::Top,
            rpv_image::ChromaLocation::BottomLeft,
            rpv_image::ChromaLocation::Bottom,
        ] {
            let mut s = settings([66, 50], [129, 95]);
            s.source.crop = [1, 1];
            s.source.visible = [63, 47];
            s.color.chroma_location = Some(location);
            Plan::new(s, 0).unwrap();
        }
    }
    #[test]
    fn all_chroma_formats_filters_and_odd_crops_fit_sixteen_row_groups() {
        for width in [64, 65] {
            for height in [64, 65] {
                for sx in 0..=1 {
                    for sy in 0..=1 {
                        for filter in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
                            for location in [
                                rpv_image::ChromaLocation::Left,
                                rpv_image::ChromaLocation::Center,
                                rpv_image::ChromaLocation::TopLeft,
                                rpv_image::ChromaLocation::Top,
                                rpv_image::ChromaLocation::BottomLeft,
                                rpv_image::ChromaLocation::Bottom,
                            ] {
                                let mut s = settings([width, height], [width - 3, height - 3]);
                                s.source.packing = Packing::Planar;
                                s.source.subsampling = [sx, sy];
                                s.source.crop = [1, 1];
                                s.source.visible = [width - 3, height - 3];
                                s.filter = filter;
                                s.color.chroma_location = Some(location);
                                Plan::new(s, 0).unwrap();
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn every_sixteen_row_window_must_fit_the_shared_chroma_tile() {
        let mut w = rpv_image::filter::weights(Filter::Bilinear, 64, 64, 0.0).unwrap();
        w.rows.truncate(16);
        for (i, row) in w.rows.iter_mut().enumerate() {
            let index = (i * 15 / 7) as u32;
            row.taps = vec![rpv_image::filter::Tap { index, weight: 1.0 }];
            row.central = [index, index];
        }
        assert!(
            validate_chroma_tiles(&w).is_err(),
            "eight rows fit but sixteen overflow shared storage"
        );
    }
    #[test]
    fn chroma_preload_cannot_address_outside_the_workgroup_tile() {
        let mut weights = rpv_image::filter::weights(Filter::Bilinear, 32, 64, 0.0).unwrap();
        validate_chroma_tiles(&weights).unwrap();
        weights.rows[3].taps[0].index = 32;
        assert!(validate_chroma_tiles(&weights).is_err());
    }
    #[test]
    fn production_tables_preserve_the_double_reference_weights() {
        let weights = rpv_image::filter::weights(Filter::Lanczos3, 65, 33, 0.0).unwrap();
        let table = filter_table(&weights, 1.0).unwrap();
        let low = table[7] as usize;
        assert_eq!(table.len(), 2 * low, "weight residual plane is missing");
        let mut nonzero = 0;
        for (i, row) in weights.rows.iter().enumerate() {
            let start = table[8 + 4 * i] as usize;
            for (k, tap) in row.taps.iter().enumerate() {
                let at = start + 2 * k + 1;
                let hi = f64::from(f32::from_bits(table[at]));
                let residual = f64::from(f32::from_bits(table[low + at]));
                nonzero += usize::from(residual != 0.0);
                assert!((hi + residual - tap.weight).abs() < 1e-14);
            }
        }
        assert!(nonzero > 0, "fixture no longer distinguishes FP32 rounding");
    }
    #[test]
    fn scale_table_bounds_cover_shifted_taps_and_antiring_centers() {
        let plan = Plan::new(settings([21, 193], [33, 19]), 0).unwrap();
        let mut shifted = plan.scale_weights([-2.75, 3.5]).unwrap();
        assert!(shifted[0].antiring_enabled());
        assert_ne!(shifted[0].rows[16].central, plan.scale_x.rows[16].central);
        assert_ne!(shifted[1].rows[16].central, plan.scale_y.rows[16].central);
        let mut spans = [false; 2];
        for weights in &mut shifted {
            let last = weights.rows.last_mut().unwrap();
            assert!(last.taps.iter().all(|tap| tap.index != 0));
            last.central[0] = 0;
            let table = filter_table(weights, 1.0).unwrap();
            let low = table[7] as usize;
            assert_eq!(table.len(), 2 * low);
            for (block, rows) in weights.rows.chunks(16).enumerate() {
                let indices = rows
                    .iter()
                    .flat_map(|row| row.taps.iter().map(|tap| tap.index).chain(row.central));
                let min = indices.clone().min().unwrap();
                let max = indices.max().unwrap();
                let header = low + 8 + 4 * (block * 16);
                assert_eq!(&table[header..header + 2], &[min, max]);
                let span = max - min + 1;
                spans[usize::from(span > 48)] = true;
            }
            for (i, row) in weights.rows.iter().enumerate() {
                let start = table[8 + 4 * i] as usize;
                for (k, tap) in row.taps.iter().enumerate() {
                    let at = start + 2 * k;
                    let hi = tap.weight as f32;
                    let residual = (tap.weight - f64::from(hi)) as f32;
                    assert_eq!(table[at], tap.index);
                    assert_eq!(table[at + 1], hi.to_bits());
                    assert_eq!(table[low + at + 1], residual.to_bits());
                }
            }
        }
        assert_eq!(spans, [true, true]);
    }
    #[test]
    fn neural_off_keeps_the_restore_buffer_and_on_counts_one_stage_for_cleanup_and_contour() {
        let single = 4 * (1920u64 / 2) * (1080 + 540);
        for mask in 0..16u32 {
            let (clean, dering, denoise, deband) =
                (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
            let mut s = settings([1920, 1080], [1920, 1080]);
            (s.clean, s.dering, s.denoise, s.deband.enabled) = (clean, dering, denoise, deband);
            // Today's rule: nothing set is no buffer; two or more stages need two regions.
            let stages =
                u64::from(clean) + u64::from(dering) + u64::from(denoise) + u64::from(deband);
            let today = if stages == 0 {
                0
            } else {
                single * if stages >= 2 { 2 } else { 1 }
            };
            let off = Plan::new(s.clone(), 0).unwrap();
            assert_eq!(off.restore_bytes(), today, "{mask}");
            assert!(!off.neural());
            // The network is one stage in place of cleanup and contour.
            s.neural = true;
            let on = Plan::new(s, 0).unwrap();
            let after = u64::from(denoise) + u64::from(deband);
            assert_eq!(
                on.restore_bytes(),
                single * if after >= 1 { 2 } else { 1 },
                "{mask}"
            );
        }
        let mut s = settings([1280, 720], [1280, 720]);
        s.neural = true;
        s.edge = true;
        s.output = [2560, 1440];
        s.canvas = s.output;
        let twice = Plan::new(s, 0).unwrap();
        assert!(twice.neural_2x());
        assert_eq!(twice.scaler_source(), [2560, 1440]);
        assert_eq!(
            twice.restored_bytes(),
            0,
            "no restore planes, no edge plane"
        );
    }
    #[test]
    fn cleanup_and_deband_share_scratch_with_distinct_compact_plane_regions() {
        for (source, output, uploads) in [
            ([3840, 2160], [2560, 1440], 24_883_200),
            ([1920, 1080], [3840, 2160], 6_220_800),
            ([3840, 2160], [3840, 2160], 24_883_200),
        ] {
            for deband in [false, true] {
                let mut s = settings(source, output);
                s.clean = true;
                s.deband.enabled = deband;
                let p = Plan::new(s, uploads).unwrap();
                let single = 4
                    * u64::from(source[0].div_ceil(2))
                    * u64::from(source[1] + source[1].div_ceil(2));
                assert_eq!(p.restore_bytes(), single * if deband { 2 } else { 1 });
                assert!(p.nominal_bytes() <= BUDGET);
                assert!(p.float_extents.len() <= 2);
            }
        }
    }
    #[test]
    fn contour_alone_needs_one_region_and_two_stages_need_two_within_budget() {
        let source = [3840, 2160];
        let single = 4 * u64::from(source[0] / 2) * u64::from(source[1] + source[1] / 2);
        for (clean, deband, dering, regions) in [
            (false, false, true, 1),
            (true, false, true, 2),
            (false, true, true, 2),
            (true, true, true, 2),
            (false, false, false, 0),
        ] {
            let mut s = settings(source, [2560, 1440]);
            s.clean = clean;
            s.dering = dering;
            s.deband.enabled = deband;
            let p = Plan::new(s, 24_883_200).unwrap();
            assert_eq!(p.restore_bytes(), single * regions);
            assert!(p.nominal_bytes() <= BUDGET);
            assert!(p.float_extents.len() <= 2);
        }
    }
    #[test]
    fn noise_reducer_alone_needs_one_region_and_more_stages_need_two_within_budget() {
        let source = [3840, 2160];
        let single = 4 * u64::from(source[0] / 2) * u64::from(source[1] + source[1] / 2);
        for (clean, dering, deband, regions) in [
            (false, false, false, 1),
            (true, false, false, 2),
            (false, true, false, 2),
            (false, false, true, 2),
            (true, true, true, 2),
        ] {
            let mut s = settings(source, [2560, 1440]);
            s.denoise = true;
            s.clean = clean;
            s.dering = dering;
            s.deband.enabled = deband;
            let p = Plan::new(s, 24_883_200).unwrap();
            assert_eq!(p.restore_bytes(), single * regions);
            assert!(p.nominal_bytes() <= BUDGET);
            assert!(p.float_extents.len() <= 2);
        }
    }
    #[test]
    fn guard_needs_no_region_alone_and_the_second_one_after_any_luma_stage() {
        let source = [3840, 2160];
        let single = 4 * u64::from(source[0] / 2) * u64::from(source[1] + source[1] / 2);
        for (clean, dering, denoise, deband, regions) in [
            (false, false, false, false, 0),
            (false, false, false, true, 1),
            (true, false, false, false, 2),
            (false, true, false, false, 2),
            (false, false, true, false, 2),
            (true, true, true, true, 2),
        ] {
            let mut s = settings(source, [2560, 1440]);
            s.guard = true;
            s.clean = clean;
            s.dering = dering;
            s.denoise = denoise;
            s.deband.enabled = deband;
            let p = Plan::new(s, 24_883_200).unwrap();
            assert_eq!(p.restore_bytes(), single * regions);
            assert!(p.nominal_bytes() <= BUDGET);
            assert!(p.float_extents.len() <= 2);
        }
        // The key alone changes nothing for a source that restores nothing.
        let mut s = settings(source, [2560, 1440]);
        let before = Plan::new(s.clone(), 24_883_200).unwrap().restore_bytes();
        s.guard = true;
        assert_eq!(Plan::new(s, 24_883_200).unwrap().restore_bytes(), before);
    }
    #[test]
    fn restore_is_compact_and_only_allocated_for_supported_enabled_sources() {
        for depth in [8, 10, 12] {
            for subsampling in [[1, 1], [1, 0], [0, 0]] {
                for enabled in [false, true] {
                    let mut s = settings([131, 67], [262, 134]);
                    s.source.packing = Packing::Planar;
                    s.source.depth = depth;
                    s.color.bit_depth = depth;
                    s.source.subsampling = subsampling;
                    s.deband.enabled = enabled;
                    let expected = enabled;
                    let p = Plan::new(s, 0).unwrap();
                    assert_eq!(p.restore_bytes() != 0, expected);
                    if expected {
                        let cw = 131u64.div_ceil(1 << subsampling[0]);
                        let ch = 67u64.div_ceil(1 << subsampling[1]);
                        assert_eq!(p.restore_bytes(), 4 * (66 * 67 + cw * ch));
                    }
                    assert!(p.float_extents.len() <= 2);
                }
            }
        }
        let mut s440 = settings([131, 67], [262, 134]);
        s440.source.packing = Packing::Planar;
        s440.source.subsampling = [0, 1];
        s440.deband.enabled = true;
        assert_eq!(Plan::new(s440, 0).unwrap().restore_bytes(), 0);
        let mut s = settings([3840, 2160], [2560, 1440]);
        s.deband.enabled = true;
        assert!(Plan::new(s, 24_883_200).unwrap().nominal_bytes() <= BUDGET);
    }
    #[test]
    fn four_k_paths_fit_without_half_precision_or_a_third_float_image() {
        for (src, dst, uploads) in [
            ([3840, 2160], [2560, 1440], 24_883_200),
            ([1920, 1080], [3840, 2160], 6_220_800),
            ([3840, 2160], [3840, 2160], 24_883_200),
        ] {
            let p = Plan::new(settings(src, dst), uploads).unwrap();
            assert!(p.nominal_bytes <= BUDGET);
            assert!(p.float_extents.len() <= 2);
            assert!(p.float_extents[p.linear_index][0] >= dst[0]);
            assert!(p.float_extents[p.linear_index][1] >= dst[1]);
        }
    }
    #[test]
    fn the_slicing_buffers_count_in_the_budget_of_a_network_plan() {
        // 1080p to 1440p with the 1x network: the hold buffer and the second upload fit.
        let mut s = settings([1920, 1080], [2560, 1440]);
        s.neural = true;
        let small = Plan::new(s, 3_110_400).unwrap();
        let classic = Plan::new(settings([1920, 1080], [2560, 1440]), 3_110_400).unwrap();
        assert_eq!(
            small.nominal_bytes() - classic.nominal_bytes(),
            16 * 1920 * 1080 + 3_110_400 + 960,
            "the hold buffer, the second upload, and the slice params buffer"
        );
        // 4K to 1440p: the classic plan fits, the network plan does not (it used to pass here
        // and fail when the pipeline reserved the hold buffer).
        let mut s = settings([3840, 2160], [2560, 1440]);
        assert!(Plan::new(s.clone(), 24_883_200).is_ok());
        s.neural = true;
        assert!(Plan::new(s, 24_883_200).is_err());
    }
    #[test]
    fn the_2x_network_at_1080_lines_fits_its_own_ceiling_and_nothing_else_moves() {
        let twice = |src: [u32; 2], out: [u32; 2], canvas: [u32; 2], upload: u64| {
            let mut s = settings(src, out);
            s.canvas = canvas;
            s.neural = true;
            s.edge = true;
            Plan::new(s, upload)
        };
        // 1080p (and its 1088 coded lines) on 1440p, 4K and a 3440x1440 canvas, with the
        // largest upload (10-bit 4:2:0 on the CPU path).
        for (src, out, canvas) in [
            ([1920, 1080], [2560, 1440], [2560, 1440]),
            ([1920, 1080], [3840, 2160], [3840, 2160]),
            ([1920, 1080], [2560, 1440], [3440, 1440]),
            ([1920, 1088], [2560, 1451], [2560, 1451]),
        ] {
            let p = twice(src, out, canvas, 6_220_800).unwrap();
            assert!(
                p.nominal_bytes() > BUDGET || out[1] == 2160,
                "{src:?} {canvas:?}"
            );
            assert!(p.nominal_bytes() <= NEURAL_2X_BUDGET, "{src:?} {canvas:?}");
            assert_eq!(p.budget(), NEURAL_2X_BUDGET);
            // The scaler reads the network's 2x picture.
            assert_eq!(p.scaler_source(), [src[0] * 2, src[1] * 2]);
        }
        // Fused Pass 14 + Pass 1 H keeps 1080p 2x within 400 MiB for 3440x1935 too; 5K stays refused.
        assert!(twice([1920, 1080], [5120, 2880], [5120, 2880], 6_220_800).is_err());
        let p_1440 = twice([1920, 1080], [2560, 1440], [2560, 1440], 6_220_800).unwrap();
        assert!(p_1440.fuse_2x_scale_h());
        assert_eq!(p_1440.float_extents(), &[[2560, 2160], [2560, 1440]]);
        assert_eq!(p_1440.bindings(21), (0, 0));
        assert_eq!(p_1440.bindings(2), (0, 1));
        assert_eq!(p_1440.bindings(4), (1, 2));
        // 720 and 480 lines on 4K (> 1440 canvas height) get NEURAL_2X_BUDGET instead of false
        // NoRoom.
        for (src, depth) in [([1280, 720], 8), ([1280, 720], 10), ([854, 480], 10)] {
            let mut s = settings(src, [3840, 2160]);
            s.canvas = [3840, 2160];
            s.target.bit_depth = depth;
            s.neural = true;
            s.edge = true;
            assert_eq!(budget_for(&s), NEURAL_2X_BUDGET, "{src:?}");
            let p = Plan::new(s, 1_382_400).unwrap();
            assert!(p.nominal_bytes() <= NEURAL_2X_BUDGET, "{src:?} {depth}");
        }
        // Every plan without the 2x network keeps the old ceiling: 4K with the 1x network still
        // does not fit, and a classic plan reports 256 MiB.
        let mut s = settings([3840, 2160], [2560, 1440]);
        s.neural = true;
        assert!(Plan::new(s.clone(), 24_883_200).is_err());
        s.edge = true;
        s.neural = false;
        assert_eq!(budget_for(&s), BUDGET);
        assert_eq!(
            Plan::new(settings([1920, 1080], [2560, 1440]), 0)
                .unwrap()
                .budget(),
            BUDGET
        );
    }
    #[test]
    fn edge_stage_doubles_what_the_scaler_reads_and_stays_within_the_budget_or_fails_cleanly() {
        let mut s = settings([1280, 720], [2560, 1440]);
        let off = Plan::new(s.clone(), 1_382_400).unwrap();
        assert_eq!(off.scaler_source(), [1280, 720]);
        assert_eq!(off.restored_bytes(), off.restore_bytes());
        s.edge = true;
        let on = Plan::new(s.clone(), 1_382_400).unwrap();
        assert_eq!(on.scaler_source(), [2560, 1440]);
        // Two source-sized words per pixel follow the restore planes.
        assert_eq!(on.restored_bytes(), on.restore_bytes() + 8 * 1280 * 720);
        assert_eq!(on.float_extents()[0], [2560, 1440]);
        assert!(on.nominal_bytes() <= BUDGET);
        // 1080p marked and shown at 1440p: reduction from 2x, separable.
        let mut s = settings([1920, 1080], [2560, 1440]);
        s.edge = true;
        let marked = Plan::new(s, 3_110_400).unwrap();
        assert!(!marked.polar_scale() && marked.nominal_bytes() <= BUDGET);
        // 1080p to 4K: the 2x picture is the canvas size, one float image, inside the budget.
        let mut s = settings([1920, 1080], [3840, 2160]);
        s.edge = true;
        assert!(Plan::new(s, 3_110_400).unwrap().nominal_bytes() <= BUDGET);
        // 1080p to 5K: 2x is smaller than the canvas, two large float images: refused.
        let mut s = settings([1920, 1080], [5120, 2880]);
        s.edge = true;
        assert!(Plan::new(s, 3_110_400).is_err());
        // The guided chroma runs inside the stage.
        let mut s = settings([1280, 720], [2560, 1440]);
        s.chroma_guided = true;
        s.edge = true;
        assert!(Plan::new(s, 1_382_400).is_ok());
        // Sources the stage does not serve.
        for change in [
            (|s: &mut Settings| s.source.subsampling = [0, 0]) as fn(&mut Settings),
            |s| s.source.packing = Packing::Gbr,
            |s| s.color.transfer = 16,
        ] {
            let mut s = settings([1280, 720], [2560, 1440]);
            change(&mut s);
            s.edge = true;
            assert!(Plan::new(s, 1_382_400).is_err());
        }
    }
    #[test]
    fn separable_passes_never_overwrite_their_scale_input() {
        for (src, dst, passes) in [
            ([8, 8], [8, 16], vec![(2, (0, 1))]),
            ([8, 8], [16, 8], vec![(1, (0, 1))]),
            ([8, 8], [16, 16], vec![(1, (0, 1)), (2, (1, 0))]),
        ] {
            let p = Plan::new(settings(src, dst), 0).unwrap();
            for (mode, expected) in passes {
                assert_eq!(p.bindings(mode), expected);
            }
            assert_eq!(p.bindings(4), (p.linear_index, p.float_extents.len()));
        }
    }
    #[test]
    fn polar_upscale_is_one_pass_into_the_canvas_and_downscale_stays_separable() {
        let polar = |src, dst| {
            let mut s = settings(src, dst);
            s.filter = Filter::PolarCubic;
            s
        };
        let p = Plan::new(polar([1920, 1080], [2560, 1440]), 0).unwrap();
        assert!(p.polar_scale && p.polar_chroma);
        assert_eq!(p.float_extents, vec![[1920, 1080], [2560, 1440]]);
        assert_eq!(p.linear_index, 1);
        assert_eq!(p.bindings(1), (0, 1));
        for (src, dst) in [
            ([2560, 1440], [1920, 1080]),
            ([64, 64], [64, 64]),
            ([64, 64], [128, 32]),
        ] {
            let p = Plan::new(polar(src, dst), 0).unwrap();
            assert!(!p.polar_scale, "{src:?}->{dst:?}");
        }
        let mut s = polar([64, 48], [128, 96]);
        s.source.subsampling = [1, 0];
        s.source.packing = Packing::Planar;
        assert!(!Plan::new(s, 0).unwrap().polar_chroma);
        use rpv_image::filter::Domain;
        // SDR polar upscaling is gamma-encoded, HDR is PQ-encoded, separable stays linear.
        let p = Plan::new(polar([64, 48], [128, 96]), 0).unwrap();
        assert!(matches!(p.scale_domain, Domain::Gamma { white } if white > 0.0));
        let mut s = polar([64, 48], [128, 96]);
        s.color.transfer = 16;
        s.source_peak_nits = 1000.0;
        assert_eq!(Plan::new(s, 0).unwrap().scale_domain, Domain::Pq);
        let p = Plan::new(polar([128, 96], [64, 48]), 0).unwrap();
        assert_eq!(p.scale_domain, Domain::Linear);
        assert_eq!(
            Plan::new(settings([64, 48], [128, 96]), 0)
                .unwrap()
                .scale_domain,
            Domain::Linear
        );
        let mut s = settings([64, 48], [128, 96]);
        assert!(Plan::new(s.clone(), 0).unwrap().ipt.is_none());
        s.tone_domain = ToneDomain::Ipt;
        assert!(Plan::new(s, 0).unwrap().ipt.is_some());
    }
    #[test]
    fn full_resolution_overlay_canvas_and_letterbox_are_budgeted() {
        let mut s = settings([3840, 1608], [2560, 1072]);
        s.canvas = [2560, 1440];
        s.origin = [0, 184];
        let p = Plan::new(s.clone(), 18_524_160).unwrap();
        assert!(p.float_extents[p.linear_index][1] >= 1440);
        s.origin[1] = 400;
        assert!(Plan::new(s, 0).is_err());
    }
    #[test]
    fn native_crop_keeps_the_full_chroma_lattice() {
        let mut s = settings([66, 50], [129, 95]);
        s.source.visible = [63, 47];
        s.source.crop = [1, 1];
        let p = Plan::new(s, 0).unwrap();
        assert_eq!(p.chroma_x.source_len, 33);
        assert_eq!(p.chroma_x.rows.len(), 66);
        assert_eq!(p.chroma_y.rows.len(), 50);
    }
    #[test]
    fn dynamic_peak_cannot_measure_a_white_below_target_black() {
        let mut s = settings([8, 8], [8, 8]);
        s.measure_peak = true;
        s.tone = ToneMap::Spline;
        s.target.black_nits = 2.0;
        assert!(Plan::new(s.clone(), 0).is_err());
        s.target.black_nits = 0.0;
        Plan::new(s, 0).unwrap();
    }
    #[test]
    fn invalid_or_unbudgeted_inputs_fail_before_gpu() {
        let mut s = settings([65, 49], [129, 95]);
        s.source.crop = [1, 0];
        assert!(Plan::new(s, 0).is_err());
        let mut s = settings([65, 49], [129, 95]);
        s.color.transfer = 255;
        assert!(Plan::new(s, 0).is_err());
        let s = settings([3840, 2160], [7680, 4320]);
        assert!(Plan::new(s, 0).is_err());
    }
    #[test]
    fn smpte_240m_source_is_planned() {
        let mut s = settings([65, 49], [129, 95]);
        s.color.matrix = 7;
        s.color.transfer = 7;
        s.color.range = rpv_image::Range::Full;
        Plan::new(s, 0).unwrap();
    }
    #[test]
    fn write_scale_table_matches_filter_table_word_for_word() {
        let mut table = Vec::new();
        let mut low = Vec::new();
        for filter in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
            for (src, dst) in [([21, 193], [33, 19]), ([1920, 1080], [2560, 1440])] {
                let mut s = settings(src, dst);
                s.filter = filter;
                let plan = Plan::new(s, 0).unwrap();
                let shifted = plan.scale_weights([-2.75, 1.375]).unwrap();
                for (axis, (&shift, w)) in [-2.75, 1.375].iter().zip(&shifted).enumerate() {
                    let expected = filter_table(w, plan.settings.antiring).unwrap();
                    plan.write_scale_table(axis, shift, &mut table, &mut low)
                        .unwrap();
                    assert_eq!(table, expected, "{filter:?} {src:?}->{dst:?} axis={axis}");
                }
            }
        }
    }
    #[test]
    fn pure_sdr_skips_512kib_pq_table_in_nominal_budget() {
        let sdr = settings([1920, 1080], [2560, 1440]);
        assert!(!needs_pq_table(&sdr));
        let mut hdr = sdr.clone();
        hdr.source_peak_nits = 1000.0;
        assert!(needs_pq_table(&hdr));
        assert_eq!(
            Plan::new(hdr, 0).unwrap().nominal_bytes() - Plan::new(sdr, 0).unwrap().nominal_bytes(),
            crate::transfer_table::BYTES as u64
        );
    }
}
