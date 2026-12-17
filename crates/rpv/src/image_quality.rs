//! Opt-in image graph parameters and source upload validation, independent of WSI.
use crate::playback::Frame;
use rpv_core::{PixelFormat, VideoFrame, VideoMetadata};
use rpv_image::{Filter, Target, ToneDomain, ToneMap};
use rpv_image_vk::{
    Error, Result,
    graph::{Packing, Settings, Source},
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub target: Target,
    pub deband: bool,
    pub clean: bool,
    pub dering: bool,
    pub denoise: bool,
    /// The grain guard stage (`image-grain-guard`); the floor it uses is per file.
    pub grain_guard: bool,
    /// Edge-directed 2x luma enlargement before the scaler, where it applies.
    pub edge_upscale: bool,
    /// The neural stage key; what it does per picture is `neural::decide`.
    pub neural: crate::neural::NeuralKey,
    pub grain: bool,
    pub chroma_guided: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            target: Target::sdr(203.0),
            deband: false,
            clean: false,
            dering: false,
            denoise: false,
            grain_guard: false,
            edge_upscale: false,
            neural: Default::default(),
            grain: false,
            chroma_guided: false,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub picture: u64,
    pub metadata: VideoMetadata,
    pub settings: Settings,
    pub overlay: u64,
    pub grain: Vec<u8>,
    /// The file has a measured grain model: the contour cleanup then limits itself to
    /// -6/+2 codes. Per frame, so it lives here and not in `Settings`.
    pub grain_model: bool,
    /// The file's flat-area texture floor for the grain guard (zeros: none measured, or the
    /// key is off). Per frame like the grain model, so a late scan redraws the picture.
    pub grain_floor: [f64; 8],
    /// The edge key is on (`Options::edge_upscale`).
    pub edge_upscale: bool,
    /// The file is a master enlarged before encoding (background scan). It arrives after
    /// playback started, so it is set per frame like the grain model; the one change it can
    /// cause in `settings` rebuilds the pipeline once.
    pub upscaled_master: bool,
    /// The camera lock's move of the picture inside the scaler (source pixels).
    pub shift: [f32; 2],
}
/// The edge stage runs on 4:2:0 SDR sources when the picture is enlarged at least 1.5x on both
/// axes, or when the file is a marked upscaled master and the enlargement is at least 1.2x
/// on both axes (a marked 1918x1036 file on a 1920x1080 screen stays on today's path).
fn wants_edge(settings: &Settings, upscaled_master: bool) -> bool {
    let (s, out) = (settings.source, settings.output);
    let supported = s.subsampling == [1, 1]
        && matches!(s.depth, 8 | 10)
        && s.packing != Packing::Gbr
        && !matches!(settings.color.transfer, 16 | 18);
    let enlarged = out[0] > s.visible[0] && out[1] > s.visible[1];
    let one_and_a_half = (0..2).all(|i| out[i] * 2 >= s.visible[i] * 3);
    let one_and_a_fifth = (0..2).all(|i| out[i] * 5 >= s.visible[i] * 6);
    supported && enlarged && (one_and_a_half || upscaled_master && one_and_a_fifth)
}
impl Key {
    pub fn restrict_gentle_cleanup(&mut self, allowed: bool) {
        if !allowed {
            self.metadata.cleanup_codec = None;
        }
    }
    /// The 2x picture did not fit: drop the stage and keep it off for this key.
    pub fn forbid_edge(&mut self) {
        self.edge_upscale = false;
        self.settings.edge = false;
    }
    /// A network runs on this picture: the 1x network inside the restore stage, or with `double`
    /// the 2x network, which takes the edge stage's place and geometry. Either way the network
    /// wins over the edge stage; the edge stage's own key comes back when the network is off.
    /// Only sources the stage handles qualify. Returns whether the network is on.
    pub fn set_neural(&mut self, on: bool, double: bool) -> bool {
        let s = self.settings.source;
        self.settings.neural = on
            && s.subsampling == [1, 1]
            && matches!(s.depth, 8 | 10)
            && s.packing != Packing::Gbr
            && !matches!(self.settings.color.transfer, 16 | 18);
        self.settings.edge = if self.settings.neural {
            double
        } else {
            self.edge_upscale && wants_edge(&self.settings, self.upscaled_master)
        };
        self.settings.neural
    }
    pub fn set_upscaled_master(&mut self, marked: bool) {
        self.upscaled_master = marked;
        self.settings.edge = self.edge_upscale && wants_edge(&self.settings, marked);
    }
    pub fn set_grain(
        &mut self,
        model: Option<&rpv_image::restore::grain::Model>,
        loss: f64,
        ramp: f64,
    ) {
        use rpv_image::restore::grain;
        self.grain.clear();
        let s = self.settings.source;
        if self.metadata.stream_grain
            || matches!(self.settings.color.transfer, 16 | 18)
            || s.subsampling != [1, 1]
            || !matches!(s.depth, 8 | 10)
            || s.packing == Packing::Gbr
        {
            return;
        }
        if let Some(model) = model {
            let missing = grain::missing(model, loss, ramp);
            if !grain::is_empty(&missing) {
                self.grain = grain::encode(&missing);
            }
        }
    }

    pub fn requires_pipeline(&self, current: &Settings) -> bool {
        self.settings != *current
    }
}
#[derive(Default)]
pub struct Cache {
    accepted: Option<Key>,
}
impl Cache {
    pub fn picture(&self) -> Option<u64> {
        self.accepted.as_ref().map(|k| k.picture)
    }
    pub fn needs_redraw(&self, key: &Key) -> bool {
        self.accepted.as_ref() != Some(key)
    }
    /// Commit only after successful queue submission; an abandoned recording may retry.
    pub fn submitted(&mut self, key: Key) {
        self.accepted = Some(key);
    }
    pub fn invalidate(&mut self) {
        self.accepted = None;
    }
}
pub fn layout(format: PixelFormat) -> (Packing, [u8; 2], u8) {
    use PixelFormat::*;
    let packing = match format {
        Nv12 => Packing::Nv12,
        P010 => Packing::P010,
        Gbrp10 | Gbrp12 => Packing::Gbr,
        _ => Packing::Planar,
    };
    let sub = match format {
        Yuv420p | Yuv420p10 | Yuv420p12 | Nv12 | P010 => [1, 1],
        Yuv422p | Yuv422p10 | Yuv422p12 => [1, 0],
        Yuv440p | Yuv440p10 | Yuv440p12 => [0, 1],
        _ => [0, 0],
    };
    (packing, sub, format.bit_depth())
}
/// Tight byte length of `canonical_into(frame, ...)` without copying or allocating.
pub fn canonical_len(frame: &VideoFrame) -> Result<u64> {
    let (packing, sub, depth) = layout(frame.format);
    let [w, h] = [frame.width, frame.height];
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err(Error::Invalid("quality upload extent"));
    }
    let cw = w.div_ceil(1 << sub[0]);
    let ch = h.div_ceil(1 << sub[1]);
    let component = if depth > 8 { 2usize } else { 1 };
    let packed = matches!(packing, Packing::Nv12 | Packing::P010);
    if frame.planes.len() != if packed { 2 } else { 3 } {
        return Err(Error::Invalid("quality upload plane count"));
    }
    let mut total = 0usize;
    for (i, p) in frame.planes.iter().enumerate() {
        let row = if i == 0 {
            w
        } else {
            cw * if packed { 2 } else { 1 }
        } as usize
            * component;
        let rows = if i == 0 { h } else { ch } as usize;
        let end = p
            .stride
            .checked_mul(rows - 1)
            .and_then(|n| n.checked_add(row));
        if p.stride < row || end.is_none_or(|n| n > p.data.len()) {
            return Err(Error::Invalid("quality upload truncated plane"));
        }
        let bytes = row
            .checked_mul(rows)
            .ok_or(Error::Invalid("quality upload overflow"))?;
        total = total
            .checked_add(bytes)
            .filter(|&t| t <= 128 * 1024 * 1024)
            .ok_or(Error::Invalid("quality upload budget"))?;
    }
    Ok(total as u64)
}

/// Writes `frame`'s planes tightly into `dst` (returning total bytes written), using a single
/// contiguous copy per plane when `stride == row`.
pub fn write_canonical_into(frame: &VideoFrame, dst: &mut [u8]) -> Result<usize> {
    let total = canonical_len(frame)? as usize;
    if dst.len() < total {
        return Err(Error::Invalid("quality upload destination bound"));
    }
    let (packing, sub, depth) = layout(frame.format);
    let [w, h] = [frame.width, frame.height];
    let cw = w.div_ceil(1 << sub[0]);
    let ch = h.div_ceil(1 << sub[1]);
    let component = if depth > 8 { 2usize } else { 1 };
    let packed = matches!(packing, Packing::Nv12 | Packing::P010);
    let mut offset = 0usize;
    for (i, p) in frame.planes.iter().enumerate() {
        let row = if i == 0 {
            w
        } else {
            cw * if packed { 2 } else { 1 }
        } as usize
            * component;
        let rows = if i == 0 { h } else { ch } as usize;
        if p.stride == row {
            let bytes = row * rows;
            dst[offset..offset + bytes].copy_from_slice(&p.data[..bytes]);
            offset += bytes;
        } else {
            for y in 0..rows {
                dst[offset..offset + row]
                    .copy_from_slice(&p.data[y * p.stride..y * p.stride + row]);
                offset += row;
            }
        }
    }
    Ok(total)
}

/// Packs `frame`'s planes tightly into `out`, reusing its capacity without heap reallocation.
pub fn canonical_into(frame: &VideoFrame, out: &mut Vec<u8>) -> Result<()> {
    let total = canonical_len(frame)? as usize;
    out.resize(total, 0);
    write_canonical_into(frame, out)?;
    Ok(())
}

pub fn canonical(frame: &VideoFrame) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    canonical_into(frame, &mut out)?;
    Ok(out)
}
pub fn request(frame: &Frame, canvas: [u32; 2], overlay: u64) -> Result<Key> {
    request_with(frame, canvas, overlay, Options::default())
}
pub fn request_with(
    frame: &Frame,
    canvas: [u32; 2],
    overlay: u64,
    options: Options,
) -> Result<Key> {
    options
        .target
        .validate()
        .map_err(|_| Error::Invalid("quality output target"))?;
    if canvas.contains(&0) || canvas.iter().any(|&n| n > 8192) {
        return Err(Error::Invalid("quality canvas"));
    }
    let visible = [frame.width(), frame.height()];
    if visible.contains(&0) {
        return Err(Error::Invalid("quality visible extent"));
    }
    let source = match frame {
        Frame::Cpu(f) => {
            let (packing, subsampling, depth) = layout(f.format);
            Source {
                extent: visible,
                crop: [0, 0],
                visible,
                subsampling,
                packing,
                depth,
            }
        }
        Frame::Gpu(f) => {
            let (packing, depth) = match f.format {
                ash::vk::Format::G8_B8R8_2PLANE_420_UNORM => (Packing::Nv12, 8),
                ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 => (Packing::P010, 10),
                _ => return Err(Error::Invalid("quality native format")),
            };
            Source {
                extent: f.extent(),
                crop: f.crop,
                visible,
                subsampling: [1, 1],
                packing,
                depth,
            }
        }
    };
    let metadata = frame.metadata();
    let resolved_all = metadata.resolve_for(source.depth, visible[1]);
    let resolved = resolved_all.metadata;
    let mut color = resolved.color.value;
    if source.packing == Packing::Gbr
        && resolved_all.origins.matrix == rpv_core::video_metadata::Origin::Preset
    {
        color.matrix = 0;
    }
    let source_peak_nits = if matches!(color.transfer, 16 | 18) {
        resolved
            .light
            .and_then(|v| v.value.max_cll)
            .filter(|&v| v > 0)
            .map(f64::from)
            .or_else(|| {
                resolved
                    .mastering
                    .and_then(|v| v.value.max_luminance)
                    .filter(|&v| v > 0)
                    .map(|v| f64::from(v) / 10000.0)
            })
            // libplacebo's fallback without metadata: PQ's nominal 10000
            // nits, HLG's 1000 (as the mpv reference).
            .unwrap_or(if color.transfer == 16 {
                10000.0
            } else {
                1000.0
            })
    } else {
        203.0
    };
    // A declared shape scales the two axes by different ratios; the plan and its scaler
    // take each axis on its own (weights, polar centres, edge and network triggers).
    let [x, y, w, h] = crate::display_shape::rect(canvas, visible, metadata.display_shape);
    let output = [w as u32, h as u32];
    let origin = [x as u32, y as u32];
    let full_hd = u64::from(source.extent[0]) * u64::from(source.extent[1]) <= 1920 * 1088;
    let mut key = Key {
        picture: frame.identity(),
        metadata,
        overlay,
        grain: Vec::new(),
        grain_model: false,
        grain_floor: [0.0; 8],
        edge_upscale: options.edge_upscale,
        upscaled_master: false,
        shift: [0.0; 2],
        settings: Settings {
            source,
            output,
            canvas,
            origin,
            color,
            target: options.target,
            source_peak_nits,
            // Polar Catmull-Rom upscaling of the source-primary signal (gamma SDR,
            // PQ HDR, as mpv --sigmoid-upscaling=no; downscaling stays separable):
            // v27's texture contrast, round dots; continuous full antiringing;
            // BT.2390 on IPT intensity with hull desaturation, gamut clip.
            filter: Filter::PolarCubic,
            tone: ToneMap::Bt2390,
            tone_domain: ToneDomain::Ipt,
            antiring: 1.0,
            dither: true,
            deband: rpv_image::noise::Deband {
                enabled: options.deband,
                ..Default::default()
            },
            deblock: options.clean && options.dering,
            clean: options.clean,
            dering: options.dering,
            // Denoise remains capped at 1080p (and off by default); grain guard protects
            // native film grain after cleanup/contour at every resolution including 4K.
            denoise: options.denoise && full_hd,
            guard: options.grain_guard,
            edge: false,
            neural: false,
            chroma_guided: options.chroma_guided,
            // As the mpv reference (--hdr-compute-peak=no): the static
            // metadata, or the nominal fallback, sets the source peak.
            measure_peak: false,
            linear_fp16: false,
        },
    };
    key.set_upscaled_master(false);
    Ok(key)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{ColorInfo, Plane, VideoFrameParts};
    fn frame(format: PixelFormat) -> VideoFrame {
        sized(format, [3, 3])
    }
    fn sized(format: PixelFormat, [width, height]: [u32; 2]) -> VideoFrame {
        VideoFrame::new(VideoFrameParts {
            pts: 0,
            width,
            height,
            format,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![],
        })
    }
    #[test]
    fn changing_cleanup_scope_redraws_a_held_picture_without_rebuilding() {
        use rpv_core::video_metadata::CleanupCodec;
        let mut decoded = sized(PixelFormat::Yuv420p, [704, 480]);
        decoded.set_cleanup_codec(Some(CleanupCodec::H264));
        let frame = Frame::Cpu(decoded);
        let mut off = request(&frame, [2560, 1440], 0).unwrap();
        off.restrict_gentle_cleanup(true);
        assert_eq!(off.metadata.cleanup_codec, Some(CleanupCodec::H264));
        let mut on = request(&frame, [2560, 1440], 0).unwrap();
        on.restrict_gentle_cleanup(false);
        assert_eq!(on.metadata.cleanup_codec, None);
        assert!(!on.requires_pipeline(&off.settings));

        let mut cache = Cache::default();
        cache.submitted(off.clone());
        assert!(cache.needs_redraw(&on));
        cache.submitted(on.clone());
        assert!(!cache.needs_redraw(&on));
        assert!(cache.needs_redraw(&off));
    }
    #[test]
    fn noise_reducer_stays_off_above_1080p_while_grain_guard_stays_active() {
        let on = Options {
            denoise: true,
            grain_guard: true,
            ..Default::default()
        };
        for (size, expected_denoise) in [
            ([1920, 1080], true),
            ([1920, 1088], true),
            ([3840, 2160], false),
        ] {
            let f = Frame::Cpu(sized(PixelFormat::Yuv420p, size));
            let key = request_with(&f, size, 0, on).unwrap();
            assert_eq!(
                (key.settings.denoise, key.settings.guard),
                (expected_denoise, true)
            );
        }
    }
    #[test]
    fn a_declared_shape_scales_each_axis_on_its_own() {
        use rpv_image_vk::graph::Plan;
        // Texhnolyze 01: 704x480 stored, 853:480 declared, on 2560x1440.
        let mut texhnolyze = sized(PixelFormat::Yuv420p, [704, 480]);
        texhnolyze.set_display_shape(Some([853, 480]));
        let f = Frame::Cpu(texhnolyze);
        let key = request(&f, [2560, 1440], 0).unwrap();
        assert_eq!(key.settings.source.visible, [704, 480]);
        assert_eq!(
            (key.settings.output, key.settings.origin),
            ([2559, 1440], [0, 0])
        );
        // 3.64 across, 3.0 down: one polar pass from the stored pixels.
        let plan = Plan::new(key.settings.clone(), 0).unwrap();
        assert!(plan.polar_scale());
        assert_eq!(plan.scaler_source(), [704, 480]);
        // With the edge stage, 1.82 and 1.5 from the doubled picture.
        let on = Options {
            edge_upscale: true,
            ..Options::default()
        };
        let key = request_with(&f, [2560, 1440], 0, on).unwrap();
        assert!(key.settings.edge);
        let plan = Plan::new(key.settings.clone(), 0).unwrap();
        assert!(plan.polar_scale());
        assert_eq!(plan.scaler_source(), [1408, 960]);
        // Narrower on one axis, equal on the other: the separable path takes it.
        let mut wide = sized(PixelFormat::Yuv420p, [1920, 1080]);
        wide.set_display_shape(Some([4, 3]));
        let key = request(&Frame::Cpu(wide), [1440, 1080], 0).unwrap();
        assert_eq!(
            (key.settings.output, key.settings.origin),
            ([1440, 1080], [0, 0])
        );
        assert!(!Plan::new(key.settings.clone(), 0).unwrap().polar_scale());
        // Square pixels keep today's rectangle.
        let square = Frame::Cpu(sized(PixelFormat::Yuv420p, [704, 480]));
        let key = request(&square, [2560, 1440], 0).unwrap();
        assert_eq!(
            (key.settings.output, key.settings.origin),
            ([2112, 1440], [224, 0])
        );
    }
    #[test]
    fn edge_stage_follows_key_enlargement_hdr_and_the_upscaled_master_mark() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let on = Options {
            edge_upscale: true,
            ..Options::default()
        };
        // Key off: never, whatever the mark says.
        let mut key = request(&f, [64, 64], 0).unwrap();
        key.set_upscaled_master(true);
        assert!(!key.settings.edge);
        // Key on, 3 to 64: far above 1.5x.
        let mut key = request_with(&f, [64, 64], 0, on).unwrap();
        assert!(key.settings.edge);
        // HDR transfer: off.
        key.settings.color.transfer = 16;
        key.set_upscaled_master(false);
        assert!(!key.settings.edge);
        key.settings.color.transfer = 1;
        key.set_upscaled_master(false);
        assert!(key.settings.edge);
        // 3 to 4 is under 1.5x: only the mark turns it on, and that rebuilds once.
        let mut key = request_with(&f, [4, 4], 0, on).unwrap();
        assert!(!key.settings.edge);
        let before = key.settings.clone();
        key.set_upscaled_master(true);
        assert!(key.settings.edge && key.requires_pipeline(&before));
        key.set_upscaled_master(false);
        assert!(!key.settings.edge);
        // The mark alone needs at least 1.2x on both axes: 1918x1036 on 1920x1080 stays off,
        // 1600x900 on 1920x1080 (exactly 1.2x) turns on, one pixel less does not.
        let mut key = request_with(&f, [4, 4], 0, on).unwrap();
        for (visible, out, wanted) in [
            ([1918, 1036], [1920, 1080], false),
            ([1600, 900], [1920, 1080], true),
            ([1601, 900], [1920, 1080], false),
            ([1600, 901], [1920, 1080], false),
            ([1280, 720], [1920, 1080], true),
        ] {
            key.settings.source.visible = visible;
            key.settings.output = out;
            key.set_upscaled_master(true);
            assert_eq!(key.settings.edge, wanted, "{visible:?} to {out:?}");
            // Without the mark only the 1.5x rule applies (1280x720 to 1920x1080 is 1.5x).
            key.set_upscaled_master(false);
            assert_eq!(key.settings.edge, visible == [1280, 720]);
        }
        // A marked file that is not enlarged stays off (3 to 3).
        let mut key = request_with(&f, [3, 3], 0, on).unwrap();
        key.set_upscaled_master(true);
        assert!(!key.settings.edge);
        // The budget refusal switches it off for good.
        let mut key = request_with(&f, [64, 64], 0, on).unwrap();
        key.forbid_edge();
        key.set_upscaled_master(true);
        assert!(!key.settings.edge);
    }
    #[test]
    fn measured_grain_changes_cache_without_rebuilding_and_respects_stream_hdr_and_formats() {
        use rpv_image::restore::grain;
        assert!(!Options::default().grain);
        let mut g = grain::empty();
        g.num_y_points = 1;
        g.point_y_scaling[0] = 24;
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let mut key = request(&f, [128, 128], 0).unwrap();
        let settings = key.settings.clone();
        let mut cache = Cache::default();
        cache.submitted(key.clone());
        key.set_grain(Some(&g), 1.0, 1.0);
        assert!(!key.grain.is_empty());
        assert!(cache.needs_redraw(&key));
        assert!(!key.requires_pipeline(&settings));
        cache.submitted(key.clone());
        key.set_grain(Some(&g), 1.0, 1.0);
        assert!(!cache.needs_redraw(&key));
        key.metadata.stream_grain = true;
        key.set_grain(Some(&g), 1.0, 1.0);
        assert!(key.grain.is_empty());
        key.metadata.stream_grain = false;
        for transfer in [16, 18] {
            key.settings.color.transfer = transfer;
            key.set_grain(Some(&g), 1.0, 1.0);
            assert!(key.grain.is_empty());
        }
        key.settings = settings;
        key.set_grain(Some(&g), 0.0, 1.0);
        assert!(key.grain.is_empty());
        for format in [
            PixelFormat::Yuv420p12,
            PixelFormat::Yuv422p,
            PixelFormat::Yuv444p,
        ] {
            let mut key = request(&Frame::Cpu(frame(format)), [128, 128], 0).unwrap();
            key.set_grain(Some(&g), 1.0, 1.0);
            assert!(key.grain.is_empty());
        }
    }
    #[test]
    fn guided_chroma_option_reaches_the_graph_and_invalidates_retained_pixels() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let a = request(&f, [128, 128], 1).unwrap();
        assert!(!a.settings.chroma_guided);
        let b = request_with(
            &f,
            [128, 128],
            1,
            Options {
                chroma_guided: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(b.settings.chroma_guided);
        assert!(b.requires_pipeline(&a.settings));
        let mut cache = Cache::default();
        cache.submitted(a);
        assert!(cache.needs_redraw(&b));
        cache.submitted(b.clone());
        assert!(!cache.needs_redraw(&b));
    }
    #[test]
    fn image_options_reach_the_graph_and_invalidate_cached_pixels() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let a = request(&f, [2560, 1440], 1).unwrap();
        assert!(!a.settings.deband.enabled);
        assert_eq!(a.settings.filter, Filter::PolarCubic);
        assert_eq!(a.settings.tone_domain, ToneDomain::Ipt);
        assert_eq!(a.settings.antiring, 1.0);
        let options = Options {
            deband: true,
            ..Default::default()
        };
        let b = request_with(&f, [2560, 1440], 1, options).unwrap();
        assert!(b.settings.deband.enabled);
        let mut cache = Cache::default();
        cache.submitted(a.clone());
        assert!(cache.needs_redraw(&b));
        let hdr = Target {
            primaries: 9,
            transfer: rpv_image::OutputTransfer::H273(16),
            black_nits: 0.0,
            peak_nits: 1000.0,
            bit_depth: 10,
        };
        let c = request_with(
            &f,
            [2560, 1440],
            1,
            Options {
                target: hdr,
                ..options
            },
        )
        .unwrap();
        assert_eq!(c.settings.target, hdr);
        assert!(cache.needs_redraw(&c));
        assert!(
            request_with(
                &f,
                [2560, 1440],
                1,
                Options {
                    target: Target::sdr(f64::NAN),
                    ..options
                }
            )
            .is_err()
        );
    }
    #[test]
    fn twelve_bit_odd_upload_keeps_sample_bits_and_excludes_padding() {
        let mut f = frame(PixelFormat::Yuv420p12);
        f.planes = vec![
            Plane {
                stride: 8,
                data: vec![
                    0x34, 0x02, 0xab, 0x01, 0xff, 0x0f, 0xee, 0xee, 1, 0, 2, 0, 3, 0, 0xee, 0xee,
                    4, 0, 5, 0, 6, 0,
                ],
            },
            Plane {
                stride: 6,
                data: vec![7, 0, 8, 0, 0xee, 0xee, 9, 0, 10, 0],
            },
            Plane {
                stride: 4,
                data: vec![11, 0, 12, 0, 13, 0, 14, 0],
            },
        ];
        let bytes = canonical(&f).unwrap();
        assert_eq!(bytes.len(), 34);
        assert_eq!(&bytes[..6], &[0x34, 0x02, 0xab, 0x01, 0xff, 0x0f]);
        assert_eq!(
            &bytes[18..],
            &[7, 0, 8, 0, 9, 0, 10, 0, 11, 0, 12, 0, 13, 0, 14, 0]
        );
        f.planes[1].data.pop();
        assert!(canonical(&f).is_err());
    }
    #[test]
    fn neural_stays_off_unless_asked_wins_over_the_edge_stage_and_skips_unsupported_sources() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let key = request(&f, [2560, 1440], 1).unwrap();
        let mut off = key.clone();
        assert!(!off.settings.neural && !off.set_neural(false, false));
        assert_eq!(off, key, "off leaves the key as it was");
        let mut on = key.clone();
        on.settings.edge = true;
        // The 1x network beats the edge stage; the 2x network takes over its geometry.
        assert!(on.set_neural(true, false) && !on.settings.edge);
        let mut twice = key.clone();
        twice.settings.edge = false;
        assert!(twice.set_neural(true, true) && twice.settings.edge && twice.settings.neural);
        // Turning the network off hands the edge stage back to its own key.
        let mut back = key.clone();
        back.edge_upscale = true;
        back.set_upscaled_master(false);
        let edge_alone = back.settings.edge;
        assert!(back.set_neural(true, false) && !back.settings.edge);
        assert!(!back.set_neural(false, false) && back.settings.edge == edge_alone);
        let mut hdr = key.clone();
        hdr.settings.color.transfer = 16;
        assert!(!hdr.set_neural(true, true) && !hdr.settings.edge);
        let mut planar = key;
        planar.settings.source.subsampling = [0, 0];
        assert!(!planar.set_neural(true, false));
    }
    #[test]
    fn cache_includes_picture_metadata_canvas_and_overlay_and_commits_only_on_submit() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let key = request(&f, [2560, 1440], 1).unwrap();
        let mut cache = Cache::default();
        assert!(cache.needs_redraw(&key));
        assert!(cache.needs_redraw(&key));
        cache.submitted(key.clone());
        assert!(!cache.needs_redraw(&key));
        let another = Frame::Cpu(frame(PixelFormat::Yuv420p));
        assert!(cache.needs_redraw(&request(&another, [2560, 1440], 1).unwrap()));
        for changed in [
            request(&f, [1920, 1080], 1).unwrap(),
            request(&f, [2560, 1440], 2).unwrap(),
        ] {
            assert!(cache.needs_redraw(&changed));
        }
        let mut changed = key.clone();
        changed.metadata.decoded.color.value.transfer = 16;
        assert!(cache.needs_redraw(&changed));
        cache.invalidate();
        assert!(cache.needs_redraw(&key));
    }

    #[test]
    fn changing_quantizer_redraws_retained_picture_without_rebuilding_pipeline() {
        let original = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let before = request(&original, [1920, 1080], 0).unwrap();
        let Frame::Cpu(original) = original else {
            unreachable!()
        };
        let mut metadata = original.metadata();
        metadata.quantizer = Some(rpv_core::Quantizer::h26x(
            rpv_core::QuantizerCodec::Hevc,
            30,
        ));
        let after = request(
            &Frame::Cpu(original.with_metadata(metadata)),
            [1920, 1080],
            0,
        )
        .unwrap();
        let mut cache = Cache::default();
        cache.submitted(before.clone());
        assert_eq!(before.picture, after.picture);
        assert!(cache.needs_redraw(&after));
        assert!(!after.requires_pipeline(&before.settings));
        assert_eq!(after.metadata.quantizer, metadata.quantizer);
    }
    #[test]
    fn a_picture_stored_like_its_source_shares_the_pipeline_and_a_new_stream_does_not() {
        // The geometry `request_with` takes from a card-decoded 1080-line H.264 picture: stored
        // 1088 lines tall. That the motion module's pictures are stored like their sources is
        // `motion_gpu`'s `pictures_made_from_decoded_ones_are_stored_like_them`.
        let stored = |visible: [u32; 2], extent: [u32; 2], crop: [u32; 2]| {
            let mut key = request(
                &Frame::Cpu(sized(PixelFormat::Nv12, visible)),
                [2560, 1440],
                0,
            )
            .unwrap();
            key.settings.source.extent = extent;
            key.settings.source.crop = crop;
            key
        };
        for (visible, extent) in [
            ([1920, 1080], [1920, 1088]),
            ([1440, 1080], [1440, 1088]),
            ([1920, 1080], [1920, 1080]),
            ([1280, 720], [1280, 720]),
        ] {
            let decoded = stored(visible, extent, [0, 0]);
            let between = stored(visible, extent, [0, 0]);
            assert!(!between.requires_pipeline(&decoded.settings), "{visible:?}");
            assert!(!decoded.requires_pipeline(&between.settings), "{visible:?}");
        }
        let decoded = stored([1920, 1080], [1920, 1088], [0, 0]);
        // Stored at its own extent, as the in-between pictures were: rebuilt at every switch.
        assert!(stored([1920, 1080], [1920, 1080], [0, 0]).requires_pipeline(&decoded.settings));
        // A real change of the stream still rebuilds: size, crop, format.
        assert!(stored([1440, 1080], [1440, 1088], [0, 0]).requires_pipeline(&decoded.settings));
        assert!(stored([1920, 1072], [1920, 1088], [0, 8]).requires_pipeline(&decoded.settings));
        let mut ten = stored([1920, 1080], [1920, 1088], [0, 0]);
        ten.settings.source.packing = Packing::P010;
        ten.settings.source.depth = 10;
        assert!(ten.requires_pipeline(&decoded.settings));
    }

    #[test]
    fn zero_overlay_key_stays_invariant_across_osd_changes_for_pre_osd_caching() {
        let f = Frame::Cpu(frame(PixelFormat::Yuv420p));
        let k0 = request_with(&f, [2560, 1440], 0, Options::default()).unwrap();
        let k1 = request_with(&f, [2560, 1440], 0, Options::default()).unwrap();
        let mut cache = Cache::default();
        cache.submitted(k0);
        assert!(!cache.needs_redraw(&k1));
        let k_opt = request_with(
            &f,
            [2560, 1440],
            0,
            Options {
                deband: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(cache.needs_redraw(&k_opt));
    }

    #[test]
    fn canonical_into_and_len_match_canonical_and_reuse_scratch() {
        for fmt in [
            PixelFormat::Yuv420p,
            PixelFormat::Yuv420p10,
            PixelFormat::Nv12,
            PixelFormat::P010,
            PixelFormat::Gbrp10,
        ] {
            let mut f = frame(fmt);
            f.width = 4;
            f.height = 4;
            f.planes = match fmt {
                PixelFormat::Yuv420p => vec![
                    Plane {
                        stride: 6,
                        data: (0u8..24).collect(),
                    },
                    Plane {
                        stride: 4,
                        data: (100u8..108).collect(),
                    },
                    Plane {
                        stride: 4,
                        data: (200u8..208).collect(),
                    },
                ],
                PixelFormat::Yuv420p10 => vec![
                    Plane {
                        stride: 10,
                        data: (0u8..40).collect(),
                    },
                    Plane {
                        stride: 6,
                        data: (100u8..112).collect(),
                    },
                    Plane {
                        stride: 6,
                        data: (200u8..212).collect(),
                    },
                ],
                PixelFormat::Nv12 => vec![
                    Plane {
                        stride: 6,
                        data: (0u8..24).collect(),
                    },
                    Plane {
                        stride: 6,
                        data: (100u8..112).collect(),
                    },
                ],
                PixelFormat::P010 => vec![
                    Plane {
                        stride: 10,
                        data: (0u8..40).collect(),
                    },
                    Plane {
                        stride: 10,
                        data: (100u8..120).collect(),
                    },
                ],
                PixelFormat::Gbrp10 => vec![
                    Plane {
                        stride: 10,
                        data: (0u8..40).collect(),
                    },
                    Plane {
                        stride: 10,
                        data: (40u8..80).collect(),
                    },
                    Plane {
                        stride: 10,
                        data: (80u8..120).collect(),
                    },
                ],
                _ => unreachable!(),
            };
            let want = canonical(&f).unwrap();
            assert_eq!(canonical_len(&f).unwrap(), want.len() as u64, "{fmt:?}");
            let mut scratch = Vec::new();
            canonical_into(&f, &mut scratch).unwrap();
            assert_eq!(scratch, want, "{fmt:?}");
            let ptr = scratch.as_ptr();
            let cap = scratch.capacity();
            canonical_into(&f, &mut scratch).unwrap();
            assert_eq!(scratch, want, "{fmt:?} second call");
            assert_eq!(scratch.as_ptr(), ptr, "{fmt:?} reallocated scratch");
            assert_eq!(scratch.capacity(), cap);
        }
    }

    #[test]
    fn write_canonical_into_contiguous_fast_path_matches_padded_rows() {
        let mut tightly_packed = VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: 4,
            height: 2,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: 4,
                    data: vec![1, 2, 3, 4, 5, 6, 7, 8],
                },
                Plane {
                    stride: 2,
                    data: vec![9, 10],
                },
                Plane {
                    stride: 2,
                    data: vec![11, 12],
                },
            ],
        });
        let expected = canonical(&tightly_packed).unwrap();
        let mut direct = vec![0u8; canonical_len(&tightly_packed).unwrap() as usize];
        let written = write_canonical_into(&tightly_packed, &mut direct).unwrap();
        assert_eq!(written, expected.len());
        assert_eq!(direct, expected);

        tightly_packed.planes[0] = Plane {
            stride: 6,
            data: vec![1, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99],
        };
        assert_eq!(canonical(&tightly_packed).unwrap(), expected);
    }
}
