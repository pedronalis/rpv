//! CPU rasterization of laid-out ASS events into libass-shaped `Image` lists.
//!
//! Each glyph becomes up to three masks (shadow, outline, fill) that follow libass's pipeline:
//! the outline is transformed with the 3D matrix, the border is stroked, both bitmaps get
//! `\blur` (Gaussian) and `\be` (box blur), the shadow is a shifted copy of the border, and the
//! border is finally thinned by half the fill coverage (`ass_fix_outline`). Mask creation is
//! cached by every transform parameter, so a static subtitle only rasterizes once; the glyphs of
//! one event are emitted shadow first, outline second and fill last, like `render_text`.

use crate::FontSelector;
use crate::drawing::parse_drawing;
use crate::geometry::{Transform, stroke_signed};
use crate::layout::{EventLayout, GlyphLayout, LayoutEngine, Rect, Scales};
use crate::raster::{Mask, be_blur, blur_sigma, gaussian_blur, rasterize, shift_quantized};
use rpv_ass::{Color, Script};
use rpv_text::outline::{Outline, Point};
use std::{collections::HashMap, sync::Arc};

/// libass turns `\blur` into a Gaussian radius with this factor (`2 / sqrt(log(256))`).
const BLUR_RADIUS_SCALE: f64 = 0.849_321_462_650_157;

/// One libass `ASS_Image`: a mask and a colour, positioned in output pixels.
///
/// `color` is `0xRRGGBBAA`, where the alpha byte is ASS transparency (`0` opaque, `255`
/// transparent), exactly like `ASS_Image.color`.
#[derive(Clone, Debug)]
pub struct Image {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub mask: Arc<[u8]>,
    pub color: u32,
}

impl Image {
    fn same(&self, other: &Image) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.w == other.w
            && self.h == other.h
            && self.stride == other.stride
            && self.color == other.color
            && (Arc::ptr_eq(&self.mask, &other.mask) || self.mask == other.mask)
    }
}

/// All images of one rendered instant, in blend order.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub images: Vec<Image>,
    /// `true` when the image list differs from the previous call (libass's `detect_change`).
    pub changed: bool,
}

/// CPU subtitle renderer: layout plus rasterization.
pub struct Renderer {
    engine: LayoutEngine,
    cache: HashMap<GlyphKey, GlyphMasks>,
    cache_bytes: usize,
    clip_cache: HashMap<ClipKey, Option<Mask>>,
    previous: Vec<Image>,
}

impl Renderer {
    /// Builds a renderer for one ASS script.
    pub fn new(script: &Script, fonts: FontSelector) -> Self {
        Renderer {
            engine: LayoutEngine::new(script, fonts),
            cache: HashMap::new(),
            cache_bytes: 0,
            clip_cache: HashMap::new(),
            previous: Vec::new(),
        }
    }

    /// Sets the output bitmap area and the video area used to scale the script.
    pub fn set_frame_size(&mut self, frame_w: u32, frame_h: u32, video_w: u32, video_h: u32) {
        self.engine
            .set_frame_size(frame_w, frame_h, video_w, video_h);
        self.cache.clear();
        self.cache_bytes = 0;
        self.clip_cache.clear();
    }

    /// Renders every visible event at `time_ms`.
    pub fn render(&mut self, time_ms: i64) -> Frame {
        self.render_frame(time_ms)
    }

    /// Whether the last frame had visible images (useful for sampling).
    pub fn has_visible_events(&mut self, time_ms: i64) -> bool {
        !self.engine.layout(time_ms).events.is_empty()
    }

    fn render_frame(&mut self, time_ms: i64) -> Frame {
        let layout = self.engine.layout(time_ms);
        let scales = self.engine.scales();
        let (frame_w, frame_h) = self.engine.frame_size();
        let mut images = Vec::new();
        let mut frame_bytes = 0usize;
        let mut glyphs_done = 0usize;
        'events: for event in &layout.events {
            let clip = self.build_clip(event, scales, frame_w, frame_h);
            for glyph in &event.glyphs {
                glyphs_done += 1;
                if glyphs_done > MAX_GLYPHS_PER_FRAME {
                    break 'events;
                }
                let key = GlyphKey::new(glyph);
                let masks = if let Some(cached) = self.cache.get(&key) {
                    cached.clone()
                } else {
                    let masks = build_masks(&mut self.engine, glyph, scales, frame_w, frame_h);
                    let bytes =
                        masks.fill.data.len() + masks.outline.data.len() + masks.shadow.data.len();
                    if self.cache.len() >= CACHE_LIMIT
                        || self.cache_bytes.saturating_add(bytes) > CACHE_BYTES
                    {
                        self.cache.clear();
                        self.cache_bytes = 0;
                    }
                    self.cache.insert(key, masks.clone());
                    self.cache_bytes = self.cache_bytes.saturating_add(bytes);
                    masks
                };
                emit_glyph(
                    glyph,
                    &masks,
                    &clip,
                    &mut images,
                    &mut frame_bytes,
                    frame_w,
                    frame_h,
                );
                if frame_bytes >= MAX_FRAME_MASK_BYTES || images.len() >= MAX_IMAGES {
                    break 'events;
                }
            }
        }
        let changed = images.len() != self.previous.len()
            || images
                .iter()
                .zip(&self.previous)
                .any(|(new, old)| !new.same(old));
        self.previous = images.clone();
        Frame { images, changed }
    }

    fn build_clip(
        &mut self,
        event: &EventLayout,
        scales: Scales,
        frame_w: u32,
        frame_h: u32,
    ) -> ClipFilter {
        let Some(clip) = &event.clip else {
            return ClipFilter::None;
        };
        if let Some(drawing) = &clip.drawing {
            // A generous margin covers bevel padding and Gaussian blur fringes, which can reach
            // past the event's ink box.
            const MARGIN: i32 = 64;
            let bounds = (
                event.ink.x.saturating_sub(MARGIN).max(0),
                event.ink.y.saturating_sub(MARGIN).max(0),
                event.ink.right().saturating_add(MARGIN).min(frame_w as i32),
                event
                    .ink
                    .bottom()
                    .saturating_add(MARGIN)
                    .min(frame_h as i32),
            );
            let key = ClipKey {
                commands: drawing.commands.clone(),
                scale: drawing.scale,
                frame_w,
                frame_h,
                bounds,
            };
            let mask = if let Some(mask) = self.clip_cache.get(&key) {
                mask.clone()
            } else {
                let mask = rasterize_clip(drawing, scales, frame_w, frame_h, bounds);
                if self.clip_cache.len() >= CACHE_LIMIT {
                    self.clip_cache.clear();
                }
                self.clip_cache.insert(key, mask.clone());
                mask
            };
            return match mask {
                Some(mask) => ClipFilter::Vector {
                    mask,
                    inverse: clip.inverse,
                },
                None => ClipFilter::None,
            };
        }
        match clip.rect {
            Some(rect) if clip.inverse => ClipFilter::InverseRect(rect),
            Some(rect) => ClipFilter::Rect(rect),
            None => ClipFilter::None,
        }
    }
}

const CACHE_LIMIT: usize = 1024;
const CACHE_BYTES: usize = 256 * 1024 * 1024;
const MAX_FRAME_MASK_BYTES: usize = 128 * 1024 * 1024;
const MAX_IMAGES: usize = 8192;
const MAX_GLYPHS_PER_FRAME: usize = 2048;

#[derive(Clone)]
struct GlyphMasks {
    fill: Mask,
    outline: Mask,
    shadow: Mask,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: u32,
    glyph: u32,
    size: u64,
    x: u64,
    y: u64,
    center_x: u64,
    center_y: u64,
    scale_x: u64,
    scale_y: u64,
    rotate_x: u64,
    rotate_y: u64,
    rotate_z: u64,
    shear_x: u64,
    shear_y: u64,
    asc: u64,
    border_x: u64,
    border_y: u64,
    shadow_x: u64,
    shadow_y: u64,
    blur: u64,
    bevel: u8,
    border_style: i32,
    pbo: u64,
    drawing: u64,
    drawing_scale: u32,
}

impl GlyphKey {
    fn new(glyph: &GlyphLayout) -> Self {
        GlyphKey {
            font: glyph.font.order,
            glyph: glyph.glyph_id,
            size: glyph.size.to_bits(),
            x: glyph.x.to_bits(),
            y: glyph.y.to_bits(),
            center_x: glyph.center_x.to_bits(),
            center_y: glyph.center_y.to_bits(),
            scale_x: glyph.scale_x.to_bits(),
            scale_y: glyph.scale_y.to_bits(),
            rotate_x: glyph.rotate_x.to_bits(),
            rotate_y: glyph.rotate_y.to_bits(),
            rotate_z: glyph.rotate_z.to_bits(),
            shear_x: glyph.shear_x.to_bits(),
            shear_y: glyph.shear_y.to_bits(),
            asc: glyph.asc.to_bits(),
            border_x: glyph.border.0.to_bits(),
            border_y: glyph.border.1.to_bits(),
            shadow_x: glyph.shadow.0.to_bits(),
            shadow_y: glyph.shadow.1.to_bits(),
            blur: glyph.blur.to_bits(),
            bevel: glyph.bevel,
            border_style: glyph.border_style,
            pbo: glyph.pbo.to_bits(),
            drawing: glyph
                .drawing
                .as_ref()
                .map_or(0, |drawing| Arc::as_ptr(drawing) as usize as u64),
            drawing_scale: glyph.drawing_scale,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ClipKey {
    commands: String,
    scale: u32,
    frame_w: u32,
    frame_h: u32,
    bounds: (i32, i32, i32, i32),
}

fn build_masks(
    engine: &mut LayoutEngine,
    glyph: &GlyphLayout,
    scales: Scales,
    _frame_w: u32,
    _frame_h: u32,
) -> GlyphMasks {
    let empty = GlyphMasks {
        fill: Mask::empty(),
        outline: Mask::empty(),
        shadow: Mask::empty(),
    };
    if !glyph.size.is_finite() || glyph.size > 1024.0 {
        return empty;
    }
    let distance = 20000.0 * scales.blur_y;
    let Some((outline, transform)) = glyph_outline(engine, glyph, scales, distance) else {
        return empty;
    };
    if transform
        .matrix()
        .iter()
        .flatten()
        .any(|value| !value.is_finite())
    {
        return empty;
    }
    let transformed = outline.transform(&transform.matrix());
    let polylines = transformed.flatten(0.12);
    if polylines.is_empty() {
        return empty;
    }
    let border_x = glyph.border.0.max(0.0) * scales.border_x;
    let border_y = glyph.border.1.max(0.0) * scales.border_y;
    let (mut fill, mut outline_mask) = if glyph.border_style == 3 {
        let x0 = glyph.x;
        let x1 = glyph.x + glyph.advance.max(1.0);
        let y0 = glyph.y - glyph.asc;
        let y1 = glyph.y + glyph.desc;
        let fill = rect_mask(x0, y0, x1, y1);
        let outline = rect_mask(x0 - border_x, y0 - border_y, x1 + border_x, y1 + border_y);
        (fill, outline)
    } else {
        let fill = rasterize(&polylines, 0);
        let outline = if border_x > 0.0 || border_y > 0.0 {
            // libass strokes both sides: the border bitmap is the ring between the outward and
            // inward offsets, so half of the border sits inside the glyph before the fill is
            // subtracted from it.
            let outer = rasterize(&stroke_signed(&polylines, border_x, border_y, 1.0), 0);
            let inner = rasterize(&stroke_signed(&polylines, border_x, border_y, -1.0), 0);
            let mut ring = outer;
            ring.subtract(&inner);
            ring
        } else {
            fill.clone()
        };
        (fill, outline)
    };

    let blur = glyph.blur.min(64.0);
    if blur > 0.0 {
        let radius_x = blur * scales.blur_x * BLUR_RADIUS_SCALE;
        let radius_y = blur * scales.blur_y * BLUR_RADIUS_SCALE;
        let sigma_x = blur_sigma(radius_x);
        let sigma_y = blur_sigma(radius_y);
        fill = gaussian_blur(&fill, sigma_x, sigma_y);
        outline_mask = gaussian_blur(&outline_mask, sigma_x, sigma_y);
    }
    let bevel = glyph.bevel.min(8);
    if bevel > 0 {
        fill = be_blur(&fill, bevel);
        outline_mask = be_blur(&outline_mask, bevel);
    }

    let mut shadow = Mask::empty();
    if glyph.shadow.0 != 0.0 || glyph.shadow.1 != 0.0 {
        let base = if border_x > 0.0 || border_y > 0.0 {
            &outline_mask
        } else {
            &fill
        };
        shadow = shift_quantized(
            base,
            glyph.shadow.0 * scales.border_x,
            glyph.shadow.1 * scales.border_y,
        );
    }
    if (border_x > 0.0 || border_y > 0.0) && glyph.border_style != 3 {
        outline_mask.subtract_half(&fill);
    }

    GlyphMasks {
        fill,
        outline: outline_mask,
        shadow,
    }
}

fn glyph_outline(
    engine: &mut LayoutEngine,
    glyph: &GlyphLayout,
    scales: Scales,
    distance: f64,
) -> Option<(Outline, Transform)> {
    if let Some(drawing) = &glyph.drawing {
        let shift = glyph.drawing_scale.saturating_sub(1).min(60);
        let unit = 1.0 / (1u64 << shift) as f64;
        let scale_x = glyph.scale_x * unit * scales.screen_x;
        let scale_y = glyph.scale_y * unit * scales.screen_y;
        let asc_units = drawing.height - glyph.pbo;
        let transform = Transform {
            scale_x,
            scale_y,
            offset_y: -asc_units * scale_y,
            x: glyph.x,
            y: glyph.y,
            center_x: glyph.center_x,
            center_y: glyph.center_y,
            ascender: glyph.asc,
            frx: glyph.rotate_x,
            fry: glyph.rotate_y,
            frz: glyph.rotate_z,
            fax: glyph.shear_x,
            fay: glyph.shear_y,
            distance,
        };
        return Some((drawing.outline.clone(), transform));
    }
    if glyph.size <= 0.0 {
        return None;
    }
    let outline = engine.glyph_outline(&glyph.font, glyph.glyph_id, glyph.size)?;
    let transform = Transform {
        scale_x: glyph.scale_x,
        scale_y: glyph.scale_y,
        offset_y: 0.0,
        x: glyph.x,
        y: glyph.y,
        center_x: glyph.center_x,
        center_y: glyph.center_y,
        ascender: glyph.asc,
        frx: glyph.rotate_x,
        fry: glyph.rotate_y,
        frz: glyph.rotate_z,
        fax: glyph.shear_x,
        fay: glyph.shear_y,
        distance,
    };
    Some(((*outline).clone(), transform))
}

fn rect_mask(x0: f64, y0: f64, x1: f64, y1: f64) -> Mask {
    let points = vec![
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x1, y1),
        Point::new(x0, y1),
    ];
    rasterize(&[points], 0)
}

#[derive(Clone)]
enum ClipFilter {
    None,
    Rect(Rect),
    InverseRect(Rect),
    Vector { mask: Mask, inverse: bool },
}

impl ClipFilter {
    fn apply(&self, mask: &mut Mask, frame_w: u32, frame_h: u32) -> bool {
        let Some(mut clipped) = mask.crop(0, 0, frame_w as i32, frame_h as i32) else {
            return false;
        };
        match self {
            ClipFilter::None => {}
            ClipFilter::Rect(rect) => {
                let Some(cropped) = clipped.crop(rect.x, rect.y, rect.right(), rect.bottom())
                else {
                    return false;
                };
                clipped = cropped;
            }
            ClipFilter::InverseRect(rect) => {
                zero_rect(&mut clipped, *rect);
            }
            ClipFilter::Vector {
                mask: clip,
                inverse,
            } => {
                if *inverse {
                    clipped.apply_inverse_clip(clip);
                } else {
                    clipped.apply_clip(clip);
                }
            }
        }
        *mask = clipped;
        !mask.is_empty()
    }
}

fn zero_rect(mask: &mut Mask, rect: Rect) {
    let mut data = mask.data.to_vec();
    let x0 = mask.x.max(rect.x);
    let y0 = mask.y.max(rect.y);
    let x1 = mask.right().min(rect.right());
    let y1 = mask.bottom().min(rect.bottom());
    for y in y0..y1 {
        for x in x0..x1 {
            data[(y - mask.y) as usize * mask.stride as usize + (x - mask.x) as usize] = 0;
        }
    }
    mask.data = Arc::from(data);
}

#[allow(clippy::too_many_arguments)]
fn emit_glyph(
    glyph: &GlyphLayout,
    masks: &GlyphMasks,
    clip: &ClipFilter,
    images: &mut Vec<Image>,
    frame_bytes: &mut usize,
    frame_w: u32,
    frame_h: u32,
) {
    let karaoke = glyph.karaoke;
    let started = karaoke.progress >= 0.5;

    if !masks.shadow.is_empty() {
        let color = color_value(&glyph.colors[3]);
        push_image(
            &masks.shadow,
            color,
            clip,
            images,
            frame_bytes,
            frame_w,
            frame_h,
        );
    }
    let outline_visible = match karaoke.kind {
        Some(rpv_ass::KaraokeKind::Outline) => started,
        _ => true,
    };
    if outline_visible && !masks.outline.is_empty() {
        let color = color_value(&glyph.colors[2]);
        push_image(
            &masks.outline,
            color,
            clip,
            images,
            frame_bytes,
            frame_w,
            frame_h,
        );
    }
    if masks.fill.is_empty() {
        return;
    }
    match karaoke.kind {
        Some(rpv_ass::KaraokeKind::Sweep) => {
            let width = karaoke.word_right - karaoke.word_left;
            let fraction = if karaoke.reversed {
                1.0 - karaoke.progress
            } else {
                karaoke.progress
            };
            let break_x = (karaoke.word_left + width * fraction).round() as i32;
            let (left_color, right_color) = if karaoke.reversed {
                (&glyph.colors[1], &glyph.colors[0])
            } else {
                (&glyph.colors[0], &glyph.colors[1])
            };
            if let Some(left) = masks.fill.crop(i32::MIN, i32::MIN, break_x, i32::MAX) {
                push_image(
                    &left,
                    color_value(left_color),
                    clip,
                    images,
                    frame_bytes,
                    frame_w,
                    frame_h,
                );
            }
            if let Some(right) = masks.fill.crop(break_x, i32::MIN, i32::MAX, i32::MAX) {
                push_image(
                    &right,
                    color_value(right_color),
                    clip,
                    images,
                    frame_bytes,
                    frame_w,
                    frame_h,
                );
            }
        }
        Some(rpv_ass::KaraokeKind::Instant) | Some(rpv_ass::KaraokeKind::Outline) => {
            let color = if started {
                &glyph.colors[0]
            } else {
                &glyph.colors[1]
            };
            push_image(
                &masks.fill,
                color_value(color),
                clip,
                images,
                frame_bytes,
                frame_w,
                frame_h,
            );
        }
        None => {
            push_image(
                &masks.fill,
                color_value(&glyph.colors[0]),
                clip,
                images,
                frame_bytes,
                frame_w,
                frame_h,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_image(
    mask: &Mask,
    color: u32,
    clip: &ClipFilter,
    images: &mut Vec<Image>,
    frame_bytes: &mut usize,
    frame_w: u32,
    frame_h: u32,
) {
    if mask.is_empty()
        || color & 0xff == 0xff
        || *frame_bytes >= MAX_FRAME_MASK_BYTES
        || images.len() >= MAX_IMAGES
    {
        return;
    }
    let mut clipped = mask.clone();
    if !clip.apply(&mut clipped, frame_w, frame_h) {
        return;
    }
    *frame_bytes = frame_bytes.saturating_add(clipped.stride as usize * clipped.h as usize);
    images.push(Image {
        x: clipped.x,
        y: clipped.y,
        w: clipped.w,
        h: clipped.h,
        stride: clipped.stride,
        mask: clipped.data.clone(),
        color,
    });
}

fn color_value(color: &Color) -> u32 {
    (u32::from(color.red) << 24)
        | (u32::from(color.green) << 16)
        | (u32::from(color.blue) << 8)
        | u32::from(color.alpha)
}

fn rasterize_clip(
    drawing: &crate::layout::ClipDrawing,
    scales: Scales,
    frame_w: u32,
    frame_h: u32,
    bounds: (i32, i32, i32, i32),
) -> Option<Mask> {
    let parsed = parse_drawing(&drawing.commands)?;
    let shift = drawing.scale.saturating_sub(1).min(60);
    let unit = 1.0 / (1u64 << shift) as f64;
    let matrix = [
        [scales.screen_x * unit, 0.0, 0.0],
        [0.0, scales.screen_y * unit, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let transformed = parsed.outline.transform(&matrix);
    let mut polylines = transformed.flatten(0.15);
    polylines.retain(|points| points.len() >= 3);
    if polylines.is_empty() {
        return None;
    }
    // The clip only matters where the event can draw; bounding the rasterizer to that box keeps a
    // huge `\clip` on a small event from costing a full-frame pass.
    let mask = crate::raster::rasterize_within(&polylines, 0, Some(bounds));
    // libass clips the raster to the frame; crop here so the clip lookup below is cheap.
    mask.crop(0, 0, frame_w as i32, frame_h as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FontSelector;
    use rpv_ass::parse_script;
    use std::path::Path;

    const ARIAL: &str = "/usr/share/fonts/msttcore/arial.ttf";

    fn renderer(ass: &str, width: u32, height: u32) -> Renderer {
        let script = parse_script(ass);
        let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
        renderer.set_frame_size(width, height, width, height);
        renderer
    }

    const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,32,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

    fn has_arial() -> bool {
        Path::new(ARIAL).exists()
    }

    #[test]
    fn a_white_glyph_produces_a_white_fill_image() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(!frame.images.is_empty());
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .expect("white fill image");
        assert!(fill.w > 4 && fill.h > 4);
        assert!(fill.mask.contains(&255));
    }

    #[test]
    fn the_border_adds_a_black_image_behind_the_fill() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(
            frame.images.iter().any(|image| image.color == 0),
            "expected the black outline image"
        );
    }

    #[test]
    fn a_shadow_is_a_shifted_copy_of_the_border() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\shad5}}A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        let shadow = frame
            .images
            .iter()
            .find(|image| image.color == 0x0000_0080)
            .expect("shadow image");
        let outline = frame
            .images
            .iter()
            .find(|image| image.color == 0)
            .expect("outline image");
        assert!(shadow.x > outline.x && shadow.y > outline.y);
    }

    #[test]
    fn a_vector_drawing_renders_without_a_font_glyph() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!(
                "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\p1\\an7\\pos(10,10)}}m 0 0 l 60 0 60 40 0 40"
            ),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(!frame.images.is_empty(), "the rectangle must be drawn");
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .unwrap();
        assert!(fill.w > 40 && fill.h > 20, "{fill:?}");
    }

    #[test]
    fn karaoke_sweep_splits_the_fill_and_changes_colour() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{{\\kf200}}ab"),
            384,
            288,
        );
        let at_start = renderer.render(1000);
        assert!(
            at_start
                .images
                .iter()
                .all(|image| image.color != 0xffff_ff00)
        );
        let half = renderer.render(2000);
        let primary = half
            .images
            .iter()
            .filter(|image| image.color == 0xffff_ff00)
            .count();
        let secondary = half
            .images
            .iter()
            .filter(|image| image.color == 0xff00_0000)
            .count();
        assert_eq!(primary, 1, "{:?}", half.images);
        assert_eq!(secondary, 1, "{:?}", half.images);
    }

    #[test]
    fn changed_is_false_for_a_repeated_instant_and_true_for_a_new_one() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let first = renderer.render(1500);
        assert!(first.changed);
        let second = renderer.render(1500);
        assert!(!second.changed);
        let third = renderer.render(4000);
        assert!(third.changed);
        assert!(third.images.is_empty());
    }

    #[test]
    fn border_style_three_draws_a_box_around_the_glyph() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let script = HEADER.replace(
            "100,100,0,0,1,2,0,2,10,10,10,1",
            "100,100,0,0,3,4,0,2,10,10,10,1",
        ) + "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A";
        let mut renderer = renderer(&script, 384, 288);
        let frame = renderer.render(1500);
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .expect("box fill");
        let outline = frame
            .images
            .iter()
            .find(|image| image.color == 0)
            .expect("box outline");
        assert!(
            outline.w > fill.w + 2 && outline.h > fill.h + 2,
            "the box border must surround the fill: {outline:?} vs {fill:?}"
        );
    }

    #[test]
    fn a_rectangle_clip_removes_pixels_outside_it() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let script = format!(
            "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\an7\\pos(10,10)\\clip(20,20,40,60)}}MMMM"
        );
        let mut renderer = renderer(&script, 384, 288);
        let frame = renderer.render(1500);
        for image in &frame.images {
            assert!(image.x >= 20 && image.x + image.w as i32 <= 40, "{image:?}");
            assert!(image.y >= 20 && image.y + image.h as i32 <= 60, "{image:?}");
        }
    }
}
