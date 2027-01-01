//! Glyph layout for ASS events.
//!
//! The renderer turns a parsed [`rpv_ass::Script`] into positioned glyphs at a video timestamp.
//! It follows libass's pipeline: apply the override tags into a per-glyph state, select fonts by
//! character coverage, shape with HarfRust, wrap the lines, place them with the style margins and
//! alignment, and finally push non-positioned events of the same layer apart.
//!
//! This stage stops before rasterization. `EventLayout::ink` is the box the event's glyphs (plus
//! border, shadow and bevel padding) cover, which is what the libass oracle's image list exposes;
//! `GlyphLayout` carries the state the rasterizer consumes in `render.rs`.

use crate::FontSelector;
use crate::drawing::{Drawing, parse_drawing};
use crate::state::{ClipState, EffectKind, GlyphStyle, RenderState, StyleData, default_style};
use rpv_ass::{KaraokeKind, Script, Span, Tag};
use rpv_text::catalog::FaceRef;
use rpv_text::outline::Outline;
use rpv_text::shape::{FaceShaper, FontMetrics, GlyphBounds};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// A rectangle in output pixels. `x`/`y` are the top-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    fn union(self, other: Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    fn shift_y(mut self, shift: i32) -> Rect {
        self.y = self.y.saturating_add(shift);
        self
    }
}

/// `\clip`/`\iclip` state, with any rectangle already converted to output pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub inverse: bool,
    /// Rectangle clip in output pixels, clipped to the video area.
    pub rect: Option<Rect>,
    /// Vector clip; the drawing commands are in script coordinates and still need outlining.
    pub drawing: Option<ClipDrawing>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipDrawing {
    pub scale: u32,
    pub commands: String,
}

/// Karaoke state of one glyph. `progress` is how much of its word is already filled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Karaoke {
    pub kind: Option<KaraokeKind>,
    pub progress: f64,
    /// libass fills right-to-left when the event's `\frz` is between 90 and 270 degrees.
    pub reversed: bool,
    /// Device-space horizontal extent of this glyph's karaoke word.
    pub word_left: f64,
    pub word_right: f64,
}

impl Default for Karaoke {
    fn default() -> Self {
        Self {
            kind: None,
            progress: 0.0,
            reversed: false,
            word_left: 0.0,
            word_right: 0.0,
        }
    }
}

/// One positioned glyph, before rasterization.
#[derive(Clone, Debug)]
pub struct GlyphLayout {
    pub glyph_id: u32,
    pub font: FaceRef,
    /// Requested weight after `\b` resolution, and whether italic was requested. The face may
    /// lack that style, in which case the rasterizer fakes it like libass.
    pub bold_weight: u16,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    /// Leading `@` font vertical rotation for CJK glyphs.
    pub vertical: bool,
    /// libass run index inside the event. Glyphs of a run share one combined bitmap before
    /// border, `\be` and `\blur`; a new run starts at a style change, a line start, a karaoke
    /// word or a vector drawing.
    pub run: u32,
    /// Baseline pen position in output pixels.
    pub x: f64,
    pub y: f64,
    /// Advance used to lay out the next glyph, including `\fsp`.
    pub advance: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotate_x: f64,
    pub rotate_y: f64,
    pub rotate_z: f64,
    pub shear_x: f64,
    pub shear_y: f64,
    /// Font pixel size used to extract the outline (0 for drawings).
    pub size: f64,
    /// Ascender and descender in output pixels, for shear and border-style 3 boxes.
    pub asc: f64,
    pub desc: f64,
    /// Rotation origin in output pixels (`\org`, or the event's base point).
    pub center_x: f64,
    pub center_y: f64,
    /// `\pbo` baseline offset of drawings, in script pixels.
    pub pbo: f64,
    /// `BorderStyle` of the glyph (1 outline, 3 opaque box).
    pub border_style: i32,
    /// Vector drawing instead of a font glyph.
    pub drawing: Option<Arc<Drawing>>,
    /// `\p` scale of the drawing.
    pub drawing_scale: u32,
    /// Primary, secondary, outline and back colours, with `\fad` already applied to alpha.
    pub colors: [rpv_ass::Color; 4],
    /// Alpha of each colour before the fade multiplier, as libass keeps for karaoke shadows.
    pub pre_fade_alpha: [u8; 4],
    /// Fade multiplier applied to `colors` (`0` when the event has no fade).
    pub fade: i32,
    pub border: (f64, f64),
    pub shadow: (f64, f64),
    pub blur: f64,
    pub bevel: u8,
    /// Outline box of this glyph in output pixels (border and shadow excluded).
    pub ink: Option<Rect>,
    pub karaoke: Karaoke,
}

/// One visible event at a timestamp.
#[derive(Clone, Debug)]
pub struct EventLayout {
    /// Index in the renderer's dialogue list (`Script::events` without comments).
    pub index: usize,
    pub layer: i32,
    pub read_order: usize,
    /// Box libass uses for collision (`EventImages::left/top/width/height`).
    pub rect: Rect,
    /// Box the event's images cover, before clipping.
    pub ink: Rect,
    pub clip: Option<Clip>,
    /// Whether libass would push this event away from earlier events in its layer.
    pub collides: bool,
    /// True when the event specified an explicit `\org(x,y)` rotation origin.
    pub has_origin: bool,
    /// libass internal alignment of the event (`\an`/`\a` applied).
    pub alignment: i32,
    /// Vertical shift applied by collision resolution.
    pub shift_y: i32,
    pub glyphs: Vec<GlyphLayout>,
    /// Character index in the event text for each glyph (karaoke and debugging).
    pub text_indexes: Vec<usize>,
}

/// All events visible at one timestamp, in layer/read-order order.
#[derive(Clone, Debug, Default)]
pub struct LayoutFrame {
    pub events: Vec<EventLayout>,
}

pub struct LayoutEngine {
    fonts: FontManager,
    styles: Vec<Arc<StyleData>>,
    events: Vec<EventData>,
    play_res: (u32, u32),
    layout_res: (u32, u32),
    has_layout_res: bool,
    scaled_border_and_shadow: bool,
    collisions_reverse: bool,
    kerning: bool,
    wrap_style: u8,
    width: u32,
    height: u32,
    screen_scale_x: f64,
    screen_scale_y: f64,
    video_offset_x: f64,
    video_offset_y: f64,
    border_scale_x: f64,
    border_scale_y: f64,
    blur_scale_x: f64,
    blur_scale_y: f64,
    last_visible: Vec<usize>,
    last_time_ms: Option<i64>,
    has_layout: bool,
    visible_scratch: Vec<usize>,
    time_index: TimeIndex,
    /// Cached initial layouts keyed by `EventData::read_order`.
    event_cache: HashMap<usize, Option<Arc<BuiltEvent>>>,
    /// Settled layouts after an event's final animation boundary, keyed by `read_order`.
    settled_cache: HashMap<usize, Arc<BuiltEvent>>,
}

/// Static interval index over event start/end times.
///
/// A frame only needs the events whose `[start, end)` contains the timestamp. Scanning the
/// whole event list on every cached frame is what made the fast path slower than libass's
/// `detect_change`; the segment tree below visits only matching events plus the path to them.
struct TimeIndex {
    /// Event indices ordered by start time.
    order: Vec<usize>,
    starts: Vec<i64>,
    /// Max `end_ms` in each node of a segment tree over `order`.
    end_max: Vec<i64>,
    leaves: usize,
}

impl TimeIndex {
    fn new(events: &[EventData]) -> Self {
        let mut order: Vec<usize> = (0..events.len()).collect();
        order.sort_by_key(|&index| (events[index].start_ms, index));
        let starts: Vec<i64> = order.iter().map(|&index| events[index].start_ms).collect();
        let leaves = order.len().next_power_of_two().max(1);
        let mut end_max = vec![i64::MIN; 2 * leaves];
        for (slot, &index) in order.iter().enumerate() {
            end_max[leaves + slot] = events[index].end_ms;
        }
        for node in (1..leaves).rev() {
            end_max[node] = end_max[2 * node].max(end_max[2 * node + 1]);
        }
        TimeIndex {
            order,
            starts,
            end_max,
            leaves,
        }
    }

    /// Appends the dialogue indices visible at `time_ms`, at most `cap`, in index order.
    fn visible(&self, events: &[EventData], time_ms: i64, cap: usize, out: &mut Vec<usize>) {
        out.clear();
        let hi = self.starts.partition_point(|&start| start <= time_ms);
        if hi == 0 {
            return;
        }
        let mut fixed = [(1usize, 0usize, self.leaves); 64];
        let mut sp = 1usize;
        let mut fallback: Vec<(usize, usize, usize)> = Vec::new();
        while sp > 0 || !fallback.is_empty() {
            let (node, left, right) = if let Some(item) = fallback.pop() {
                item
            } else {
                sp -= 1;
                fixed[sp]
            };
            if left >= hi || self.end_max[node] <= time_ms {
                continue;
            }
            if right - left == 1 {
                let index = self.order[left];
                // Recheck: a padded leaf uses `i64::MIN`, but real leaves can end early.
                if events[index].end_ms > time_ms {
                    out.push(index);
                }
                if out.len() >= cap {
                    break;
                }
                continue;
            }
            let middle = (left + right) / 2;
            if sp + 2 <= fixed.len() && fallback.is_empty() {
                fixed[sp] = (2 * node + 1, middle, right);
                fixed[sp + 1] = (2 * node, left, middle);
                sp += 2;
            } else {
                fallback.push((2 * node + 1, middle, right));
                fallback.push((2 * node, left, middle));
            }
        }
        out.sort_unstable();
    }
}

fn dynamic_event(spans: &[Span]) -> bool {
    spans.iter().any(|span| match span {
        Span::Tags(tags) => tags.iter().any(|tag| {
            matches!(
                tag,
                Tag::Move { .. }
                    | Tag::Fade(_)
                    | Tag::FadeSimple { .. }
                    | Tag::Transform(_)
                    | Tag::Karaoke { .. }
                    | Tag::KaraokeTiming { .. }
            )
        }),
        _ => false,
    })
}

/// First `\move` of an event. Only its value at the current timestamp is time-dependent; the
/// tag itself is fixed, so a cached layout can be translated instead of rebuilt.
#[derive(Clone, Copy, Debug)]
struct MoveSpec {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    t1: i32,
    t2: i32,
}

impl MoveSpec {
    /// libass's interpolation, including its first-value-wins guard against `\pos`.
    fn position(&self, elapsed_ms: i64, duration_ms: i64) -> (f64, f64) {
        let (mut t1, mut t2) = (self.t1, self.t2);
        if t1 <= 0 && t2 <= 0 {
            t1 = 0;
            t2 = duration_ms as i32;
        }
        let delta = (t2 as u32).wrapping_sub(t1 as u32);
        let t = elapsed_ms as i32;
        let k = if t <= t1 {
            0.0
        } else if t >= t2 {
            1.0
        } else {
            ((t as u32).wrapping_sub(t1 as u32)) as f64 / delta as f64
        };
        (
            k * (self.x2 - self.x1) + self.x1,
            k * (self.y2 - self.y1) + self.y1,
        )
    }
}

/// First `\fad`/`\fade` of an event, reduced to the alpha at a timestamp.
#[derive(Clone, Copy, Debug)]
enum FadeSpec {
    Simple {
        in_ms: i32,
        out_ms: i32,
    },
    Full {
        start_alpha: i32,
        mid_alpha: i32,
        end_alpha: i32,
        times: [i32; 4],
    },
}

impl FadeSpec {
    /// Time after which the fade multiplier is constant.
    fn end_ms(&self, duration_ms: i64) -> i64 {
        match *self {
            FadeSpec::Simple { .. } => duration_ms,
            FadeSpec::Full { times, .. } => {
                if times[0] == -1 && times[3] == -1 {
                    duration_ms
                } else {
                    i64::from(times[3]).max(0)
                }
            }
        }
    }

    fn alpha(&self, elapsed_ms: i64, duration_ms: i64) -> i32 {
        match *self {
            FadeSpec::Simple { in_ms, out_ms } => crate::state::interpolate_alpha(
                elapsed_ms,
                0,
                in_ms,
                (duration_ms as u32).wrapping_sub(out_ms as u32) as i32,
                duration_ms as i32,
                0xff,
                0,
                0xff,
            ),
            FadeSpec::Full {
                start_alpha,
                mid_alpha,
                end_alpha,
                times,
            } => {
                let [t1, t2, t3, t4] = times;
                let (t1, t2, t3, t4) = if t1 == -1 && t4 == -1 {
                    (
                        0,
                        t2,
                        (duration_ms as u32).wrapping_sub(t3 as u32) as i32,
                        duration_ms as i32,
                    )
                } else {
                    (t1, t2, t3, t4)
                };
                crate::state::interpolate_alpha(
                    elapsed_ms,
                    t1,
                    t2,
                    t3,
                    t4,
                    start_alpha,
                    mid_alpha,
                    end_alpha,
                )
            }
        }
    }
}

/// The `Effect` field: a Banner or vertical scroll transition.
#[derive(Clone, Copy, Debug)]
enum ScrollEffect {
    /// `Banner;delay;left-to-right;fadeaway-width`
    Banner { delay_ms: f64, left_to_right: bool },
    /// `Scroll up;y0;y1;delay` (bottom to top) and `Scroll down;y0;y1;delay` (top to bottom).
    Vertical {
        delay_ms: f64,
        top: i32,
        bottom: i32,
        up: bool,
    },
}

impl ScrollEffect {
    fn parse(event: &str, play_res: (u32, u32), layout_res: (u32, u32)) -> Option<Self> {
        if event.is_empty() {
            return None;
        }
        let mut values = [0i32; 4];
        let mut count = 0usize;
        for part in event.split(';').skip(1) {
            if count == values.len() {
                break;
            }
            values[count] = part.trim().parse().unwrap_or(0);
            count += 1;
        }
        if event.starts_with("Banner;") {
            if count < 1 {
                return None;
            }
            let scale_x = f64::from(layout_res.0) / f64::from(play_res.0.max(1));
            let mut delay = f64::from(values[0]);
            delay = f64::from((delay / scale_x).max(1.0) as i32) * scale_x;
            return Some(ScrollEffect::Banner {
                delay_ms: delay,
                left_to_right: count >= 2 && values[1] != 0,
            });
        }
        let up = if event.starts_with("Scroll up;") {
            true
        } else if event.starts_with("Scroll down;") {
            false
        } else {
            return None;
        };
        if count < 3 {
            return None;
        }
        let scale_y = f64::from(layout_res.1) / f64::from(play_res.1.max(1));
        let mut delay = f64::from(values[2]);
        delay = f64::from((delay / scale_y).max(1.0) as i32) * scale_y;
        let (top, bottom) = if values[0] < values[1] {
            (values[0], values[1])
        } else {
            (values[1], values[0])
        };
        Some(ScrollEffect::Vertical {
            delay_ms: delay,
            top,
            bottom,
            up,
        })
    }

    fn shift(&self, elapsed_ms: i64) -> f64 {
        let delay = match self {
            ScrollEffect::Banner { delay_ms, .. } | ScrollEffect::Vertical { delay_ms, .. } => {
                *delay_ms
            }
        };
        elapsed_ms as f64 / delay.max(1.0)
    }

    fn vertical_clip(self) -> Option<(i32, i32)> {
        match self {
            ScrollEffect::Vertical { top, bottom, .. } => Some((top, bottom)),
            ScrollEffect::Banner { .. } => None,
        }
    }
}

/// Everything in an event that changes with the timestamp. `layout_invariant` means the tags
/// only animate properties the rasterizer consumes (colour, alpha, border, shadow, blur, bevel,
/// scale, rotation, shear), so shaping positions can be reused.
#[derive(Clone, Debug, Default)]
struct EventTiming {
    move_spec: Option<MoveSpec>,
    fade: Option<FadeSpec>,
    scroll: Option<ScrollEffect>,
    transform: bool,
    transform_layout_invariant: bool,
    /// True when every tag inside `\t` preserves [`LayoutSignature`] as well as geometry.
    transform_signature_invariant: bool,
    transforms: Vec<(i32, i32)>,
    /// Largest `\t` end time in event-relative milliseconds (`0` means the event end).
    transform_end_ms: i64,
    karaoke: bool,
    /// Time after which every time-dependent tag has reached its final value. `i64::MAX` when
    /// something keeps changing for the whole event (karaoke, Banner, Scroll).
    settles_at_ms: i64,
}

fn timing_of_ms(
    event: &rpv_ass::Event,
    duration_ms: i64,
    play_res: (u32, u32),
    layout_res: (u32, u32),
) -> EventTiming {
    let mut timing = EventTiming {
        scroll: ScrollEffect::parse(&event.effect, play_res, layout_res),
        transform_layout_invariant: true,
        transform_signature_invariant: true,
        ..EventTiming::default()
    };
    let mut positioned = false;
    let mut faded = false;
    let mut layout_invariant = true;
    let mut signature_invariant = true;
    for span in &event.spans {
        let Span::Tags(tags) = span else { continue };
        inspect_tags(
            tags,
            &mut timing,
            &mut positioned,
            &mut faded,
            &mut layout_invariant,
            &mut signature_invariant,
            0,
            duration_ms,
        );
    }
    timing.transform_layout_invariant = layout_invariant;
    timing.transform_signature_invariant = layout_invariant && signature_invariant;
    let mut settle = 0i64;
    let mut any = false;
    if timing.transform {
        any = true;
        settle = settle.max(timing.transform_end_ms);
    }
    if let Some(spec) = timing.move_spec {
        any = true;
        let end = if spec.t1 <= 0 && spec.t2 <= 0 {
            duration_ms
        } else {
            i64::from(spec.t2)
        };
        settle = settle.max(end);
    }
    if let Some(fade) = timing.fade {
        any = true;
        settle = settle.max(fade.end_ms(duration_ms));
    }
    timing.settles_at_ms = if any && !timing.karaoke && timing.scroll.is_none() {
        settle.max(0)
    } else {
        i64::MAX
    };
    timing
}

#[allow(clippy::too_many_arguments)]
fn inspect_tags(
    tags: &[Tag],
    timing: &mut EventTiming,
    positioned: &mut bool,
    faded: &mut bool,
    layout_invariant: &mut bool,
    signature_invariant: &mut bool,
    transform_depth: usize,
    duration_ms: i64,
) {
    for tag in tags {
        if transform_depth > 0 && !matches!(tag, Tag::Transform(_)) {
            if !layout_invariant_tag(tag) {
                *layout_invariant = false;
            }
            if matches!(tag, Tag::BaselineOffset(_) | Tag::DrawingScale(_)) {
                *signature_invariant = false;
            }
        }
        match tag {
            Tag::Position { .. } => *positioned = true,
            Tag::Move {
                x1,
                y1,
                x2,
                y2,
                t1,
                t2,
            } => {
                if !*positioned && timing.move_spec.is_none() {
                    let (t1, t2) = match (t1, t2) {
                        (Some(t1), Some(t2)) => (*t1, *t2),
                        _ => (0, 0),
                    };
                    timing.move_spec = Some(MoveSpec {
                        x1: *x1,
                        y1: *y1,
                        x2: *x2,
                        y2: *y2,
                        t1,
                        t2,
                    });
                }
            }
            Tag::FadeSimple { in_ms, out_ms } => {
                if !*faded {
                    timing.fade = Some(FadeSpec::Simple {
                        in_ms: *in_ms,
                        out_ms: *out_ms,
                    });
                    *faded = true;
                }
            }
            Tag::Fade(fade) => {
                if !*faded {
                    timing.fade = Some(FadeSpec::Full {
                        start_alpha: fade.start_alpha,
                        mid_alpha: fade.mid_alpha,
                        end_alpha: fade.end_alpha,
                        times: fade.times,
                    });
                    *faded = true;
                }
            }
            Tag::Transform(transform) => {
                timing.transform = true;
                let end_i32 = if transform.end_ms == 0 {
                    duration_ms.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                } else {
                    transform.end_ms
                };
                timing.transforms.push((transform.start_ms, end_i32));
                timing.transform_end_ms = timing.transform_end_ms.max(i64::from(end_i32));
                inspect_tags(
                    &transform.tags,
                    timing,
                    positioned,
                    faded,
                    layout_invariant,
                    signature_invariant,
                    transform_depth + 1,
                    duration_ms,
                );
            }
            Tag::Karaoke { .. } | Tag::KaraokeTiming { .. } => timing.karaoke = true,
            _ => {}
        }
    }
}

fn layout_invariant_tag(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Color { .. }
            | Tag::Alpha { .. }
            | Tag::Border { .. }
            | Tag::Shadow { .. }
            | Tag::Blur(_)
            | Tag::Bevel(_)
            | Tag::Rotation { .. }
            | Tag::ShearX(_)
            | Tag::ShearY(_)
            | Tag::BaselineOffset(_)
            | Tag::DrawingScale(_)
    )
}

struct EventData {
    layer: i32,
    start_ms: i64,
    end_ms: i64,
    read_order: usize,
    spans: Vec<Span>,
    style: usize,
    margin_l: i32,
    margin_r: i32,
    margin_v: i32,
    /// An event whose tags or karaoke change with time must be laid out on every frame.
    dynamic: bool,
    timing: EventTiming,
}

impl EventData {
    /// Returns the `[start, end)` plateau in absolute ms containing `time_ms` during which this
    /// event produces bit-exact identical output, or `None` when actively animating.
    fn static_plateau(&self, time_ms: i64) -> Option<(i64, i64)> {
        if !self.dynamic {
            return Some((self.start_ms, self.end_ms));
        }
        if self.timing.scroll.is_some() || self.timing.karaoke {
            return None;
        }
        let mut p_start = self.start_ms;
        let mut p_end = self.end_ms;
        let elapsed = time_ms - self.start_ms;
        let duration_ms = self.end_ms - self.start_ms;
        if let Some(spec) = self.timing.move_spec {
            let (mut t1, mut t2) = (spec.t1, spec.t2);
            if t1 <= 0 && t2 <= 0 {
                t1 = 0;
                t2 = duration_ms as i32;
            }
            if t1 >= t2 {
                return None;
            }
            if elapsed < i64::from(t1) {
                p_end = p_end.min(self.start_ms + i64::from(t1));
            } else if elapsed >= i64::from(t2) {
                p_start = p_start.max(self.start_ms + i64::from(t2));
            } else {
                return None;
            }
        }
        if let Some(fade) = self.timing.fade {
            let (t1, t2, t3, t4) = match fade {
                FadeSpec::Simple { in_ms, out_ms } => (
                    0,
                    in_ms,
                    (duration_ms as u32).wrapping_sub(out_ms as u32) as i32,
                    duration_ms as i32,
                ),
                FadeSpec::Full { times, .. } => {
                    if times[0] == -1 && times[3] == -1 {
                        (
                            0,
                            times[1],
                            (duration_ms as u32).wrapping_sub(times[2] as u32) as i32,
                            duration_ms as i32,
                        )
                    } else {
                        (times[0], times[1], times[2], times[3])
                    }
                }
            };
            if !(0 <= t1 && t1 <= t2 && t2 <= t3 && t3 <= t4) {
                return None;
            }
            if elapsed < i64::from(t1) {
                p_end = p_end.min(self.start_ms + i64::from(t1));
            } else if elapsed < i64::from(t2) {
                return None;
            } else if elapsed < i64::from(t3) {
                p_start = p_start.max(self.start_ms + i64::from(t2));
                p_end = p_end.min(self.start_ms + i64::from(t3));
            } else if elapsed < i64::from(t4) {
                return None;
            } else {
                p_start = p_start.max(self.start_ms + i64::from(t4));
            }
        }
        for &(t1, t2) in &self.timing.transforms {
            if t1 <= t2 {
                if elapsed < i64::from(t1) {
                    p_end = p_end.min(self.start_ms + i64::from(t1));
                } else if elapsed >= i64::from(t2) {
                    p_start = p_start.max(self.start_ms + i64::from(t2));
                } else {
                    return None;
                }
            } else if elapsed < i64::from(t1) {
                p_end = p_end.min(self.start_ms + i64::from(t1));
            } else {
                p_start = p_start.max(self.start_ms + i64::from(t1));
            }
        }
        (p_start < p_end).then_some((p_start, p_end))
    }
}

const LAYOUT_CACHE_LIMIT: usize = 512;
const SHAPE_CACHE_LIMIT: usize = 4096;

/// Per-character values that decide glyph positions and advances. When a `\t` leaves all of them
/// unchanged, the cached geometry is reused and only the per-glyph style is refreshed.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutSignature {
    face: u32,
    size: u64,
    spacing: u64,
    drawing: u64,
    drawing_scale: u32,
    pbo: u64,
}

/// Layout of an event at its start time. It is valid for every timestamp as long as the only
/// time-dependent state is a translation, a fade or karaoke progress; `layout_event` patches those
/// onto a clone instead of rebuilding shaping, wrapping and placement.
#[derive(Clone)]
struct BuiltEvent {
    layout: EventLayout,
    words: Vec<Option<KaraokeWord>>,
    signature: Vec<LayoutSignature>,
}

/// One shaped run: face, text and every option that changes the glyph stream.
///
/// Shaping is size-independent above the fixed 256-pixel ppem libass uses: HarfRust lays out at
/// a constant 26.6 scale and the pixel size only multiplies the result afterwards. Caching the
/// base advances without the size means a `\fs` animation reuses them instead of shaping the run
/// again on every frame.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeKey {
    face: u32,
    text: String,
    rtl: bool,
    spacing: bool,
    kerning: bool,
}

/// Font database plus the caches layout needs per face/glyph/size.
type LastCharEntry = (Arc<str>, u16, bool, char, Option<FaceRef>);

struct FontManager {
    selector: FontSelector,
    /// fontconfig substitutes unknown families with the system sans-serif; without linking
    /// fontconfig, pick the same common default family when it is installed.
    default_family: Option<Arc<str>>,
    data: HashMap<u32, Arc<[u8]>>,
    shapers: HashMap<u32, FaceShaper>,
    primary: HashMap<(Arc<str>, u16, bool), Option<FaceRef>>,
    chars: HashMap<(Arc<str>, u16, bool, char), Option<FaceRef>>,
    has_family_cache: HashMap<Arc<str>, bool>,
    last_primary: Option<(Arc<str>, u16, bool, Option<FaceRef>)>,
    last_char: Option<LastCharEntry>,
    metrics: HashMap<(u32, u64), Option<FontMetrics>>,
    bounds: HashMap<(u32, u32, u64), Option<GlyphBounds>>,
    outlines: HashMap<(u32, u32, u64), Option<Arc<Outline>>>,
    drawings: HashMap<String, Option<Arc<Drawing>>>,
    shapes: HashMap<ShapeKey, Vec<rpv_text::shape::ShapedGlyph>>,
    /// Em size divided by the requested pixel size, per face (libass embolden strength).
    em_ratios: HashMap<u32, f64>,
}

impl FontManager {
    fn new(selector: FontSelector) -> Self {
        let default_family = [
            "Inter",
            "DejaVu Sans",
            "Liberation Sans",
            "Noto Sans",
            "Arial",
        ]
        .into_iter()
        .find(|family| selector.has_family(family))
        .map(Arc::<str>::from);
        Self {
            selector,
            default_family,
            data: HashMap::new(),
            shapers: HashMap::new(),
            primary: HashMap::new(),
            chars: HashMap::new(),
            has_family_cache: HashMap::new(),
            last_primary: None,
            last_char: None,
            metrics: HashMap::new(),
            bounds: HashMap::new(),
            outlines: HashMap::new(),
            drawings: HashMap::new(),
            shapes: HashMap::new(),
            em_ratios: HashMap::new(),
        }
    }

    fn shaper(&mut self, face: &FaceRef) -> Option<&FaceShaper> {
        if !self.shapers.contains_key(&face.order) {
            let data = match self.data.get(&face.order) {
                Some(data) => data.clone(),
                None => {
                    let data = self.selector.face_data(face)?;
                    self.data.insert(face.order, data.clone());
                    data
                }
            };
            let shaper = FaceShaper::with_instance(data, face.index, face.instance).ok()?;
            self.shapers.insert(face.order, shaper);
        }
        self.shapers.get(&face.order)
    }

    fn face_for(&mut self, style: &GlyphStyle, ch: char) -> Option<FaceRef> {
        let weight = style.weight();
        let italic = style.italic();
        if let Some((f, w, it, c, res)) = &self.last_char
            && *w == weight
            && *it == italic
            && *c == ch
            && (Arc::ptr_eq(f, &style.family) || f == &style.family)
        {
            return res.clone();
        }
        let has_family = if let Some(&cached) = self.has_family_cache.get(&style.family) {
            cached
        } else {
            let found = self.selector.has_family(&style.family);
            self.has_family_cache
                .insert(Arc::clone(&style.family), found);
            found
        };
        let family = if has_family {
            Arc::clone(&style.family)
        } else {
            Arc::clone(self.default_family.as_ref().unwrap_or(&style.family))
        };
        let primary = if let Some((f, w, it, res)) = &self.last_primary
            && *w == weight
            && *it == italic
            && (Arc::ptr_eq(f, &family) || *f == family)
        {
            res.clone()
        } else {
            let key = (Arc::clone(&family), weight, italic);
            let res = self
                .primary
                .entry(key)
                .or_insert_with(|| self.selector.select(&family, weight, italic, '\0'))
                .clone();
            self.last_primary = Some((Arc::clone(&family), weight, italic, res.clone()));
            res
        };
        let char_key = (Arc::clone(&family), weight, italic, ch);
        if let Some(cached) = self.chars.get(&char_key) {
            let resolved = cached.clone().or_else(|| primary.clone());
            self.last_char = Some((
                Arc::clone(&style.family),
                weight,
                italic,
                ch,
                resolved.clone(),
            ));
            return resolved;
        }
        let Some(primary_face) = primary else {
            let selected = self.selector.select(&family, weight, italic, ch);
            self.chars.insert(char_key, selected.clone());
            self.last_char = Some((
                Arc::clone(&style.family),
                weight,
                italic,
                ch,
                selected.clone(),
            ));
            return selected;
        };
        let covers = self
            .shaper(&primary_face)
            .is_some_and(|shaper| shaper.covers(ch));
        let selected = if covers {
            Some(primary_face)
        } else {
            self.selector
                .select(&family, weight, italic, ch)
                .or(Some(primary_face))
        };
        self.chars.insert(char_key, selected.clone());
        self.last_char = Some((
            Arc::clone(&style.family),
            weight,
            italic,
            ch,
            selected.clone(),
        ));
        selected
    }

    fn metrics(&mut self, face: &FaceRef, size: f64) -> Option<FontMetrics> {
        let key = (face.order, size.to_bits());
        if let Some(cached) = self.metrics.get(&key) {
            return *cached;
        }
        let metrics = self
            .shaper(face)
            .and_then(|shaper| shaper.metrics(size).ok());
        self.metrics.insert(key, metrics);
        metrics
    }

    fn bounds(&mut self, face: &FaceRef, glyph_id: u32, size: f64) -> Option<GlyphBounds> {
        let key = (face.order, glyph_id, size.to_bits());
        if let Some(cached) = self.bounds.get(&key) {
            return *cached;
        }
        let bounds = self
            .shaper(face)
            .and_then(|shaper| shaper.glyph_bounds(glyph_id, size).ok().flatten());
        self.bounds.insert(key, bounds);
        bounds
    }

    /// Glyph outline in screen orientation (y down), cached per face/glyph/size.
    fn outline(&mut self, face: &FaceRef, glyph_id: u32, size: f64) -> Option<Arc<Outline>> {
        let key = (face.order, glyph_id, size.to_bits());
        if let Some(cached) = self.outlines.get(&key) {
            return cached.clone();
        }
        let outline = self
            .shaper(face)
            .and_then(|shaper| shaper.outline(glyph_id, size).ok().flatten())
            .map(|outline| Arc::new(outline.flip_y()));
        self.outlines.insert(key, outline.clone());
        outline
    }

    fn em_ratio(&mut self, face: &FaceRef) -> Option<f64> {
        if let Some(ratio) = self.em_ratios.get(&face.order) {
            return Some(*ratio);
        }
        let ratio = self.shaper(face)?.em_ratio().ok()?;
        self.em_ratios.insert(face.order, ratio);
        Some(ratio)
    }

    fn drawing(&mut self, text: &str) -> Option<Arc<Drawing>> {
        if let Some(cached) = self.drawings.get(text) {
            return cached.clone();
        }
        let drawing = parse_drawing(text)
            .filter(|drawing| !drawing.is_empty())
            .map(Arc::new);
        self.drawings.insert(text.to_string(), drawing.clone());
        drawing
    }

    fn shape(
        &mut self,
        face: &FaceRef,
        text: &str,
        rtl: bool,
        spacing: bool,
        kerning: bool,
    ) -> Vec<rpv_text::shape::ShapedGlyph> {
        let key = ShapeKey {
            face: face.order,
            text: text.to_string(),
            rtl,
            spacing,
            kerning,
        };
        if let Some(cached) = self.shapes.get(&key) {
            return cached.clone();
        }
        // 256 px makes `size / 256` exactly one, so the returned advances are the rounded 26.6
        // design values at libass's shaping ppem.
        let shaped = self
            .shaper(face)
            .and_then(|shaper| shaper.shape(text, 256.0, rtl, spacing, kerning).ok())
            .unwrap_or_default();
        if self.shapes.len() >= SHAPE_CACHE_LIMIT {
            self.shapes.clear();
        }
        self.shapes.insert(key, shaped.clone());
        shaped
    }
}

/// The output-pixel scales the raster stage needs.
#[derive(Clone, Copy, Debug)]
pub struct Scales {
    pub screen_x: f64,
    pub screen_y: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub border_x: f64,
    pub border_y: f64,
    pub blur_x: f64,
    pub blur_y: f64,
}

impl LayoutEngine {
    /// Builds a layout engine for one ASS script.
    ///
    /// PlayRes (and LayoutRes, when present) come from the script. The output area defaults to
    /// PlayRes and can be changed with [`LayoutEngine::set_frame_size`]; fonts are looked up
    /// through `fonts`.
    pub fn new(script: &Script, fonts: FontSelector) -> Self {
        let play_res = script.info.play_res();
        let has_layout_res = matches!(
            (script.info.layout_res_x, script.info.layout_res_y),
            (Some(x), Some(y)) if x > 0 && y > 0
        );
        let layout_res = if has_layout_res {
            (
                script.info.layout_res_x.unwrap(),
                script.info.layout_res_y.unwrap(),
            )
        } else {
            play_res
        };
        let styles: Vec<Arc<StyleData>> = script
            .styles
            .iter()
            .map(|style| Arc::new(StyleData::from_ass(style, script.format)))
            .collect();
        let events: Vec<EventData> = script
            .events
            .iter()
            .enumerate()
            .filter(|(_, event)| event.kind == rpv_ass::EventKind::Dialogue)
            .map(|(read_order, event)| EventData {
                layer: event.layer,
                start_ms: i64::from(event.start_cs) * 10,
                end_ms: i64::from(event.end_cs) * 10,
                read_order,
                spans: event.spans.clone(),
                style: crate::state::find_style_index(&styles, &event.style).unwrap_or(usize::MAX),
                margin_l: event.margin_l,
                margin_r: event.margin_r,
                margin_v: event.margin_v,
                dynamic: dynamic_event(&event.spans)
                    || ScrollEffect::parse(&event.effect, play_res, layout_res).is_some(),
                timing: timing_of_ms(
                    event,
                    i64::from(event.duration_cs()) * 10,
                    play_res,
                    layout_res,
                ),
            })
            .collect();
        let time_index = TimeIndex::new(&events);
        let mut engine = Self {
            fonts: FontManager::new(fonts),
            styles,
            events,
            play_res,
            layout_res,
            has_layout_res,
            scaled_border_and_shadow: script.info.scaled_border_and_shadow.unwrap_or(true),
            collisions_reverse: script.info.collisions == Some(rpv_ass::Collisions::Reverse),
            kerning: script.info.kerning.unwrap_or(false),
            wrap_style: script.info.wrap_style.unwrap_or(0),
            width: play_res.0,
            height: play_res.1,
            screen_scale_x: 1.0,
            screen_scale_y: 1.0,
            video_offset_x: 0.0,
            video_offset_y: 0.0,
            border_scale_x: 1.0,
            border_scale_y: 1.0,
            blur_scale_x: 1.0,
            blur_scale_y: 1.0,
            last_visible: Vec::new(),
            last_time_ms: None,
            has_layout: false,
            visible_scratch: Vec::new(),
            time_index,
            event_cache: HashMap::new(),
            settled_cache: HashMap::new(),
        };
        engine.set_frame_size(play_res.0, play_res.1, play_res.0, play_res.1);
        engine
    }

    /// Sets the output bitmap area (`frame_w` x `frame_h`) and the video area used to scale the
    /// script. A zero video size means "same as the frame".
    pub fn set_frame_size(&mut self, frame_w: u32, frame_h: u32, video_w: u32, video_h: u32) {
        let video_w = if video_w == 0 { frame_w } else { video_w };
        let video_h = if video_h == 0 { frame_h } else { video_h };
        self.width = frame_w.max(1);
        self.height = frame_h.max(1);
        let video_w = f64::from(video_w.max(1));
        let video_h = f64::from(video_h.max(1));
        self.has_layout = false;
        self.last_time_ms = None;
        self.last_visible.clear();
        self.event_cache.clear();
        self.settled_cache.clear();
        self.screen_scale_x = video_w / f64::from(self.play_res.0.max(1));
        self.screen_scale_y = video_h / f64::from(self.play_res.1.max(1));
        self.video_offset_x = if self.width as f64 > video_w {
            (f64::from(self.width) - video_w) / 2.0
        } else {
            0.0
        };
        self.video_offset_y = if self.height as f64 > video_h {
            (f64::from(self.height) - video_h) / 2.0
        } else {
            0.0
        };
        if self.has_layout_res {
            self.blur_scale_x = video_w / f64::from(self.layout_res.0.max(1));
            self.blur_scale_y = video_h / f64::from(self.layout_res.1.max(1));
        } else if self.scaled_border_and_shadow {
            self.blur_scale_x = self.screen_scale_x;
            self.blur_scale_y = self.screen_scale_y;
        } else {
            self.blur_scale_x = 1.0;
            self.blur_scale_y = 1.0;
        }
        if self.scaled_border_and_shadow {
            self.border_scale_x = self.screen_scale_x;
            self.border_scale_y = self.screen_scale_y;
        } else {
            self.border_scale_x = self.blur_scale_x;
            self.border_scale_y = self.blur_scale_y;
        }
    }

    /// Scales used by the raster stage for this frame size.
    pub fn scales(&self) -> Scales {
        Scales {
            screen_x: self.screen_scale_x,
            screen_y: self.screen_scale_y,
            offset_x: self.video_offset_x,
            offset_y: self.video_offset_y,
            border_x: self.border_scale_x,
            border_y: self.border_scale_y,
            blur_x: self.blur_scale_x,
            blur_y: self.blur_scale_y,
        }
    }

    /// Frame area in pixels.
    pub fn frame_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Glyph outline in screen orientation, for the raster stage.
    pub fn glyph_outline(
        &mut self,
        face: &FaceRef,
        glyph_id: u32,
        size: f64,
    ) -> Option<Arc<Outline>> {
        self.fonts.outline(face, glyph_id, size)
    }

    /// Em size ratio used to reproduce libass's synthetic-bold strength.
    pub fn em_ratio(&mut self, face: &FaceRef) -> Option<f64> {
        self.fonts.em_ratio(face)
    }

    /// Evaluates frame reuse and static validity horizon in a single [`TimeIndex`] pass.
    pub fn render_probe(&mut self, time_ms: i64) -> (bool, Option<i64>) {
        let hi = self
            .time_index
            .starts
            .partition_point(|&start| start <= time_ms);
        let mut until = self.time_index.starts.get(hi).copied().unwrap_or(i64::MAX);
        self.time_index
            .visible(&self.events, time_ms, 512, &mut self.visible_scratch);
        let can_cache_horizon = self.visible_scratch.len() < 512;
        let mut unchanged = self.has_layout
            && self.last_time_ms.is_some()
            && self.visible_scratch == self.last_visible;
        let prev_time = self.last_time_ms.unwrap_or(i64::MIN);
        let mut all_static = true;
        for &index in &self.visible_scratch {
            let event = &self.events[index];
            if !event.dynamic {
                until = until.min(event.end_ms);
                continue;
            }
            if let Some((p_start, p_end)) = event.static_plateau(time_ms) {
                until = until.min(p_end);
                if !(p_start <= prev_time && prev_time < p_end) {
                    unchanged = false;
                }
            } else {
                all_static = false;
                unchanged = false;
                break;
            }
        }
        let valid_until = if can_cache_horizon && all_static {
            Some(until)
        } else {
            None
        };
        (unchanged, valid_until)
    }

    /// Whether the next [`LayoutEngine::layout`] call would return exactly the previous frame.
    ///
    /// A frame is unchanged when the same events are visible and every dynamic tag is either
    /// absent or rests on the same static plateau as the previous rendered instant.
    pub fn layout_is_unchanged(&mut self, time_ms: i64) -> bool {
        self.render_probe(time_ms).0
    }

    pub fn layout(&mut self, time_ms: i64) -> LayoutFrame {
        let mut visible = std::mem::take(&mut self.visible_scratch);
        self.time_index
            .visible(&self.events, time_ms, 512, &mut visible);
        let mut events: Vec<EventLayout> = visible
            .iter()
            .copied()
            .filter_map(|index| self.layout_event(index, time_ms))
            .collect();
        events.sort_by_key(|event| (event.layer, event.read_order));

        let mut start = 0;
        while start < events.len() {
            let layer = events[start].layer;
            let mut end = start + 1;
            while end < events.len() && events[end].layer == layer {
                end += 1;
            }
            let mut used: Vec<Rect> = Vec::new();
            let order: Vec<usize> = if self.collisions_reverse {
                (start..end).rev().collect()
            } else {
                (start..end).collect()
            };
            for idx in order {
                let event = &mut events[idx];
                if !event.collides || event.rect.is_empty() {
                    continue;
                }
                let mut rect = event.rect;
                let direction = if event.alignment & 12 == 0 { -1 } else { 1 };
                let shift = fit_rect(&mut rect, &mut used, direction);
                if shift != 0 {
                    event.shift_y = shift;
                    event.rect = event.rect.shift_y(shift);
                    event.ink = event.ink.shift_y(shift);
                    for glyph in &mut event.glyphs {
                        glyph.y += f64::from(shift);
                        if !event.has_origin {
                            glyph.center_y += f64::from(shift);
                        }
                        if let Some(ink) = &mut glyph.ink {
                            *ink = ink.shift_y(shift);
                        }
                    }
                }
            }
            start = end;
        }
        let layout = LayoutFrame { events };
        std::mem::swap(&mut self.last_visible, &mut visible);
        self.visible_scratch = visible;
        self.has_layout = true;
        self.last_time_ms = Some(time_ms);
        layout
    }

    /// Lays out one dialogue without collision resolution. `index` is its position in the
    /// dialogue list (comments skipped), not its index in `Script::events`; that original index is
    /// returned as [`EventLayout::read_order`]. Returns `None` when the event is not visible, has
    /// no drawable text, or consists only of a vector drawing.
    pub fn layout_event(&mut self, index: usize, time_ms: i64) -> Option<EventLayout> {
        if !self.is_visible(index, time_ms) {
            return None;
        }
        let read_order = self.events.get(index)?.read_order;
        if let Some(slot) = self.event_cache.get(&read_order).cloned() {
            return match slot {
                Some(cached) => self.cached_event(index, time_ms, &cached),
                None => None,
            };
        }
        let start_ms = self.events.get(index)?.start_ms;
        let built = self.build_event(index, start_ms)?;
        if self.event_cache.len() >= LAYOUT_CACHE_LIMIT {
            self.event_cache.clear();
        }
        let cached = Arc::new(built);
        self.event_cache
            .insert(read_order, Some(Arc::clone(&cached)));
        self.cached_event(index, time_ms, &cached)
    }

    /// Rebuilds an event from scratch at `time_ms`, and keeps the karaoke words and the geometry
    /// signature the cached path needs.
    fn build_event(&mut self, index: usize, time_ms: i64) -> Option<BuiltEvent> {
        let event = self.events.get(index)?;
        let style = match self.styles.get(event.style) {
            Some(style) => style.clone(),
            None => Arc::new(default_style()),
        };
        let duration_ms = event.end_ms.saturating_sub(event.start_ms);
        let mut state = RenderState::new(
            style.clone(),
            self.wrap_style,
            event.start_ms,
            duration_ms,
            time_ms,
            self.play_res,
        );
        let scroll = event.timing.scroll;
        if scroll.is_some() {
            state.detect_collisions = false;
            if matches!(scroll, Some(ScrollEffect::Banner { .. })) {
                state.wrap_style = 2;
            }
        }

        let chars = build_chars(
            &mut self.fonts,
            &mut state,
            &event.spans,
            &self.styles,
            &style,
            self.screen_scale_y,
        );
        if chars
            .iter()
            .all(|ch| ch.ch == '\n' || ch.ch.is_whitespace())
        {
            return None;
        }
        let base_rtl = state.encoding == -1;
        let alignment = state.alignment;

        let margin_l = if event.margin_l != 0 {
            event.margin_l
        } else {
            style.margin_l
        };
        let margin_r = if event.margin_r != 0 {
            event.margin_r
        } else {
            style.margin_r
        };
        let margin_v = if event.margin_v != 0 {
            event.margin_v
        } else {
            style.margin_v
        };
        let max_text_width =
            (f64::from(self.play_res.0) - f64::from(margin_l) - f64::from(margin_r))
                * self.screen_scale_x;
        let wrap_style = state.wrap_style;
        let words = karaoke_words(&chars);

        let mut placed: Vec<PlacedGlyph> = Vec::new();
        let mut line_asc: Vec<f64> = Vec::new();
        let mut line_desc: Vec<f64> = Vec::new();
        let mut line_border: Vec<(f64, f64)> = Vec::new();
        let mut char_x: Vec<Option<f64>> = vec![None; chars.len()];
        let mut char_advance: Vec<f64> = vec![0.0; chars.len()];
        let mut line_of_char: Vec<usize> = vec![usize::MAX; chars.len()];

        for explicit_line in explicit_lines(&chars) {
            let line_chars: Vec<char> = explicit_line
                .content
                .iter()
                .map(|&index| chars[index].ch)
                .collect();
            let line_rtl = base_rtl || crate::bidi::detect_paragraph_rtl(&line_chars);
            let shape = shape_line(
                &mut self.fonts,
                &chars,
                &explicit_line.content,
                line_rtl,
                self.screen_scale_x,
                self.kerning,
            );
            let widths: Vec<f64> = explicit_line
                .content
                .iter()
                .map(|&index| shape.char_widths[index])
                .collect();
            let ink: Vec<(f64, f64)> = explicit_line
                .content
                .iter()
                .map(|&index| shape.char_ink[index].unwrap_or((0.0, 0.0)))
                .collect();
            let mut wraps = wrap_line(
                &chars,
                &explicit_line.content,
                &widths,
                &ink,
                max_text_width,
                wrap_style,
            );
            if wraps.is_empty() {
                wraps.push((0, 0));
            }
            for (start, end) in wraps {
                let segment = &explicit_line.content[start..end];
                let line_index = line_asc.len();
                let line = place_line(&shape, &chars, segment, line_rtl);
                let mut asc = 0.0f64;
                let mut desc = 0.0f64;
                let mut max_border_x = 0.0f64;
                let mut max_border_y = 0.0f64;
                for glyph in &line.glyphs {
                    let glyph_style = &chars[glyph.char_index].style;
                    if let Some(drawing) = &glyph.drawing {
                        let scale_y = glyph_style.scale_y
                            * drawing_unit(glyph.drawing_scale)
                            * self.screen_scale_y;
                        asc = asc.max((drawing.height - glyph.pbo) * scale_y);
                        desc = desc.max(glyph.pbo * scale_y);
                    } else if let Some(metrics) = self.fonts.metrics(&glyph.face, glyph.size) {
                        asc = asc.max(metrics.ascender * glyph_style.scale_y);
                        desc = desc.max(metrics.descender * glyph_style.scale_y);
                    }
                    max_border_x = max_border_x.max(glyph_style.border_x);
                    max_border_y = max_border_y.max(glyph_style.border_y);
                }
                let empty_line = line.glyphs.is_empty();
                if let Some(terminator) = explicit_line.terminator {
                    let style = &chars[terminator].style;
                    // libass halves the metrics of a line that only contains the `\N` glyph.
                    let factor = if empty_line { 0.5 } else { 1.0 };
                    if let Some(face) = &chars[terminator].face
                        && let Some(metrics) = self.fonts.metrics(face, chars[terminator].size)
                    {
                        asc = asc.max(metrics.ascender * style.scale_y * factor);
                        desc = desc.max(metrics.descender * style.scale_y * factor);
                    }
                    max_border_x = max_border_x.max(style.border_x);
                    max_border_y = max_border_y.max(style.border_y);
                }
                line_asc.push(asc);
                line_desc.push(desc);
                line_border.push((max_border_x, max_border_y));
                for glyph in line.glyphs {
                    if char_x[glyph.char_index].is_none() {
                        char_x[glyph.char_index] = Some(glyph.x - glyph.offset_x);
                    }
                    char_advance[glyph.char_index] += glyph.advance;
                    line_of_char[glyph.char_index] = line_index;
                    placed.push(glyph);
                }
            }
        }
        if line_asc.is_empty() {
            return None;
        }

        // libass's `wrap_lines_measure`: a line's baseline advances by the previous line's
        // descender plus the next line's ascender.
        let line_count = line_asc.len();
        let mut line_y = vec![0.0f64; line_count];
        for line in 1..line_count {
            line_y[line] = line_y[line - 1] + line_desc[line - 1] + line_asc[line];
        }
        let text_height: f64 = line_asc
            .iter()
            .zip(&line_desc)
            .map(|(asc, desc)| asc + desc)
            .sum();

        // Horizontal alignment, from advance widths (libass's `cluster_advance`).
        let banner = matches!(scroll, Some(ScrollEffect::Banner { .. }));
        let halign = alignment & 3;
        let mut line_widths = vec![0.0f64; line_count];
        for (char_index, &x_opt) in char_x.iter().enumerate() {
            let Some(x) = x_opt else {
                continue;
            };
            let line = line_of_char[char_index];
            if line == usize::MAX {
                continue;
            }
            let advance = char_advance[char_index];
            line_widths[line] = line_widths[line].max(x + advance);
        }
        // Banner forces HALIGN_LEFT in `align_lines` but keeps the original alignment as
        // `justify`, so shorter lines are still centred/right-aligned inside the left-anchored
        // block. Other events align the whole block to the margin.
        let banner_max_width = line_widths.iter().copied().fold(0.0f64, f64::max);
        let line_shift: Vec<f64> = line_widths
            .iter()
            .map(|&width| {
                if banner {
                    match halign {
                        3 => banner_max_width - width,
                        2 => (banner_max_width - width) / 2.0,
                        _ => 0.0,
                    }
                } else {
                    match halign {
                        3 => max_text_width - width,
                        2 => (max_text_width - width) / 2.0,
                        _ => 0.0,
                    }
                }
            })
            .collect();
        for glyph in &mut placed {
            glyph.x += line_shift[line_of_char[glyph.char_index]];
        }

        let mut bbox_min = f64::INFINITY;
        let mut bbox_max = f64::NEG_INFINITY;
        for (char_index, &x_opt) in char_x.iter().enumerate() {
            let Some(x) = x_opt else {
                continue;
            };
            let line = line_of_char[char_index];
            if line == usize::MAX {
                continue;
            }
            let advance = char_advance[char_index];
            let x = x + line_shift[line];
            bbox_min = bbox_min.min(x);
            bbox_max = bbox_max.max(x + advance);
        }
        if !bbox_min.is_finite() {
            return None;
        }
        let bbox = BBox {
            x_min: bbox_min,
            x_max: bbox_max,
            y_min: -line_asc[0],
            y_max: -line_asc[0] + text_height,
        };

        let valign = alignment & 12;
        let (mut device_x, mut device_y) = if let Some((pos_x, pos_y)) = state.pos {
            let (base_x, base_y) = base_point(&bbox, alignment);
            (
                pos_x * self.screen_scale_x + self.video_offset_x - base_x,
                pos_y * self.screen_scale_y + self.video_offset_y - base_y,
            )
        } else {
            let device_x = f64::from(margin_l) * self.screen_scale_x;
            let frame_h_scaled = if self.video_offset_y != 0.0 {
                f64::from(self.height)
            } else {
                f64::from(self.play_res.1) * self.screen_scale_y
            };
            let device_y = match valign {
                4 => f64::from(margin_v) * self.screen_scale_y + line_asc[0],
                8 => frame_h_scaled / 2.0 - (bbox.y_max + bbox.y_min) / 2.0,
                _ => {
                    frame_h_scaled - f64::from(margin_v) * self.screen_scale_y - text_height
                        + line_asc[0]
                }
            };
            (device_x, device_y)
        };
        if let Some(scroll) = scroll {
            let shift = scroll.shift(time_ms - event.start_ms);
            match scroll {
                ScrollEffect::Banner { left_to_right, .. } => {
                    device_x = if left_to_right {
                        shift * self.screen_scale_x + self.video_offset_x
                            - (bbox.x_max - bbox.x_min)
                    } else {
                        (f64::from(self.play_res.0) - shift) * self.screen_scale_x
                            + self.video_offset_x
                    };
                }
                ScrollEffect::Vertical {
                    top, bottom, up, ..
                } => {
                    device_y = if up {
                        (f64::from(bottom) - shift) * self.screen_scale_y + self.video_offset_y
                            - bbox.y_min
                    } else {
                        (f64::from(top) + shift) * self.screen_scale_y + self.video_offset_y
                            - bbox.y_max
                    };
                }
            }
        }

        let border_top = (self.border_scale_y * line_border[0].1 + 0.5) as i32;
        let border_bottom = (self.border_scale_y * line_border[line_count - 1].1 + 0.5) as i32;
        let border_x = line_border
            .iter()
            .map(|&(x, _)| (self.border_scale_x * x + 0.5) as i32)
            .max()
            .unwrap_or(0);
        let rect = Rect {
            x: (device_x + bbox.x_min - f64::from(border_x) + 0.5) as i32,
            y: (device_y - line_asc[0] - f64::from(border_top)) as i32,
            width: (bbox.x_max - bbox.x_min + 2.0 * f64::from(border_x) + 0.5) as i32,
            height: (text_height + f64::from(border_top) + f64::from(border_bottom)) as i32,
        };

        let mut clip = self.device_clip(&state.clip, state.clip_active);
        if let Some((top, bottom)) = scroll.and_then(ScrollEffect::vertical_clip) {
            let y0 = (f64::from(top) * self.screen_scale_y + self.video_offset_y).round() as i32;
            let y1 = (f64::from(bottom) * self.screen_scale_y + self.video_offset_y).round() as i32;
            match &mut clip {
                Some(Clip {
                    rect: Some(rect), ..
                }) => {
                    let bottom = rect.bottom().min(y1);
                    rect.y = rect.y.max(y0);
                    rect.height = (bottom - rect.y).max(0);
                }
                Some(Clip { rect, .. }) => {
                    *rect = Some(Rect {
                        x: 0,
                        y: y0,
                        width: self.width as i32,
                        height: (y1 - y0).max(0),
                    });
                }
                None => {
                    clip = Some(Clip {
                        inverse: false,
                        rect: Some(Rect {
                            x: 0,
                            y: y0,
                            width: self.width as i32,
                            height: (y1 - y0).max(0),
                        }),
                        drawing: None,
                    });
                }
            }
        }
        let center = match state.origin {
            Some((x, y)) => (
                x * self.screen_scale_x + self.video_offset_x,
                y * self.screen_scale_y + self.video_offset_y,
            ),
            None => {
                let (bx, by) = base_point(&bbox, alignment);
                (device_x + bx, device_y + by)
            }
        };

        let mut fill_ink: Option<Rect> = None;
        let mut outline_ink: Option<Rect> = None;
        let mut shadow_ink: Option<Rect> = None;
        // Assign logical runs first from `starts_new_run` (computed in logical order), then map
        // to visual runs while walking `placed` in visual order. Walking `placed` directly with
        // `starts_new_run` fails on RTL/BiDi lines where a logical continuation glyph lands next
        // to a different-styled run (e.g. Arabic followed by colored Latin).
        let mut logical_run = vec![0u32; chars.len()];
        let mut lrun = 0u32;
        for (i, ch) in chars.iter().enumerate() {
            if i > 0
                && (ch.starts_new_run || ch.drawing.is_some() || chars[i - 1].drawing.is_some())
            {
                lrun = lrun.saturating_add(1);
            }
            logical_run[i] = lrun;
        }
        let mut char_run = vec![0u32; chars.len()];
        let mut run = 0u32;
        let mut previous: Option<(Option<usize>, Option<u32>)> = None;
        for glyph in &placed {
            let line = line_of_char
                .get(glyph.char_index)
                .copied()
                .filter(|&l| l != usize::MAX);
            let cur_logical = logical_run.get(glyph.char_index).copied();
            if let Some((prev_line, prev_logical)) = previous
                && (line != prev_line || cur_logical != prev_logical)
            {
                run = run.saturating_add(1);
            }
            char_run[glyph.char_index] = run;
            previous = Some((line, cur_logical));
        }
        let mut glyphs = Vec::with_capacity(placed.len());
        let mut text_indexes = Vec::with_capacity(placed.len());
        for glyph in &placed {
            let char = &chars[glyph.char_index];
            if char.ch == '\n'
                || line_of_char
                    .get(glyph.char_index)
                    .copied()
                    .is_none_or(|l| l == usize::MAX)
            {
                continue;
            }
            let glyph_style = &char.style;
            let x = device_x + glyph.x;
            let y = device_y + line_y[line_of_char[glyph.char_index]] - glyph.offset_y;
            let unit = drawing_unit(glyph.drawing_scale);
            let (ink_scale_x, ink_scale_y, asc, desc, bounds) =
                if let Some(drawing) = &glyph.drawing {
                    let scale_x = glyph_style.scale_x * unit * self.screen_scale_x;
                    let scale_y = glyph_style.scale_y * unit * self.screen_scale_y;
                    let asc_units = drawing.height - glyph.pbo;
                    (
                        scale_x,
                        scale_y,
                        asc_units * scale_y,
                        glyph.pbo * scale_y,
                        Some(GlyphBounds {
                            x_min: drawing.bbox.0,
                            x_max: drawing.bbox.2,
                            y_min: asc_units - drawing.bbox.3,
                            y_max: asc_units - drawing.bbox.1,
                        }),
                    )
                } else {
                    let metrics = self.fonts.metrics(&glyph.face, glyph.size);
                    (
                        glyph_style.scale_x,
                        glyph_style.scale_y,
                        metrics.map_or(0.0, |m| m.ascender * glyph_style.scale_y),
                        metrics.map_or(0.0, |m| m.descender * glyph_style.scale_y),
                        self.fonts.bounds(&glyph.face, glyph.glyph_id, glyph.size),
                    )
                };
            let glyph_ink = bounds.map(|bounds| {
                glyph_ink_rect(bounds, x, y, glyph_style, center, ink_scale_x, ink_scale_y)
            });
            if let Some(true_box) = glyph_ink {
                // libass hands FreeType bitmaps padded to a 16-pixel allocation unit; the
                // pad grows to the right and bottom only, and the image union inherits it.
                // `ass_outline_to_bitmap` grows the rasterizer box by up to two pixels of
                // safety margin before tile-aligning it to 16 pixels.
                let fill = pad_bitmap(safety_margin(true_box));
                let has_border = glyph_style.border_x != 0.0 || glyph_style.border_y != 0.0;
                let outline = if has_border {
                    pad_bitmap(safety_margin(expand(
                        true_box,
                        glyph_style.border_x * self.border_scale_x,
                        glyph_style.border_y * self.border_scale_y,
                    )))
                } else {
                    fill
                };
                fill_ink = Some(fill_ink.map_or(fill, |ink| ink.union(fill)));
                outline_ink = Some(outline_ink.map_or(outline, |ink| ink.union(outline)));
                if glyph_style.shadow_x != 0.0 || glyph_style.shadow_y != 0.0 {
                    let shadow = shift_box(
                        outline,
                        glyph_style.shadow_x * self.border_scale_x,
                        glyph_style.shadow_y * self.border_scale_y,
                    );
                    shadow_ink = Some(shadow_ink.map_or(shadow, |ink| ink.union(shadow)));
                }
            }
            glyphs.push(GlyphLayout {
                glyph_id: glyph.glyph_id,
                font: glyph.face.clone(),
                bold_weight: glyph_style.weight(),
                italic: glyph_style.italic(),
                underline: glyph_style.flags.underline,
                strikeout: glyph_style.flags.strikeout,
                vertical: glyph.drawing.is_none()
                    && glyph_style.family.starts_with('@')
                    && is_vertical_cjk(char.ch),
                run: char_run.get(glyph.char_index).copied().unwrap_or(0),
                x,
                y,
                advance: glyph.advance,
                scale_x: glyph_style.scale_x,
                scale_y: glyph_style.scale_y,
                rotate_x: glyph_style.frx,
                rotate_y: glyph_style.fry,
                rotate_z: glyph_style.frz,
                shear_x: glyph_style.fax,
                shear_y: glyph_style.fay,
                size: glyph.size,
                asc,
                desc,
                center_x: center.0,
                center_y: center.1,
                pbo: glyph.pbo,
                border_style: glyph_style.border_style,
                drawing: glyph.drawing.clone(),
                drawing_scale: glyph.drawing_scale,
                colors: glyph_style.colors,
                fade: glyph_style.fade,
                pre_fade_alpha: [
                    glyph_style.pre_fade[0].alpha,
                    glyph_style.pre_fade[1].alpha,
                    glyph_style.pre_fade[2].alpha,
                    glyph_style.pre_fade[3].alpha,
                ],
                border: (glyph_style.border_x, glyph_style.border_y),
                shadow: (glyph_style.shadow_x, glyph_style.shadow_y),
                blur: glyph_style.blur,
                bevel: glyph_style.be,
                ink: glyph_ink,
                karaoke: Karaoke::default(),
            });
            text_indexes.push(glyph.char_index);
        }

        // Composite bitmaps add the bevel padding to the union of the glyph bitmaps and are
        // allocated exactly, without a second tile alignment.
        let mut ink = fill_ink;
        if let Some(mut outline) = outline_ink {
            let padding = f64::from(
                placed
                    .iter()
                    .map(|glyph| be_padding(chars[glyph.char_index].style.be))
                    .max()
                    .unwrap_or(0),
            );
            if padding > 0.0 {
                outline = expand(outline, padding, padding);
                if let Some(fill) = fill_ink {
                    ink = Some(fill.union(outline));
                }
            }
            ink = Some(ink.map_or(outline, |ink| ink.union(outline)));
        }
        if let Some(shadow) = shadow_ink {
            let padding = f64::from(
                placed
                    .iter()
                    .map(|glyph| be_padding(chars[glyph.char_index].style.be))
                    .max()
                    .unwrap_or(0),
            );
            let shadow = if padding > 0.0 {
                expand(shadow, padding, padding)
            } else {
                shadow
            };
            ink = Some(ink.map_or(shadow, |ink| ink.union(shadow)));
        }

        apply_karaoke(&mut glyphs, &text_indexes, &words, time_ms - event.start_ms);

        Some(BuiltEvent {
            layout: EventLayout {
                index,
                layer: event.layer,
                read_order: event.read_order,
                rect,
                ink: ink.unwrap_or(rect),
                clip,
                collides: state.detect_collisions,
                has_origin: state.origin.is_some(),
                alignment,
                shift_y: 0,
                glyphs,
                text_indexes,
            },
            signature: layout_signature(&chars),
            words,
        })
    }

    /// Applies the timestamp-dependent parts of an event to its cached geometry.
    fn cached_event(
        &mut self,
        index: usize,
        time_ms: i64,
        cached: &BuiltEvent,
    ) -> Option<EventLayout> {
        let event = self.events.get(index)?;
        let read_order = event.read_order;
        let start_ms = event.start_ms;
        let duration_ms = event.end_ms - start_ms;
        let elapsed = time_ms - start_ms;
        if elapsed >= event.timing.settles_at_ms {
            if let Some(settled) = self.settled_cache.get(&read_order).cloned() {
                let mut out = settled.layout.clone();
                out.index = index;
                return Some(out);
            }
            let settled = Arc::new(self.build_event(index, time_ms)?);
            if self.settled_cache.len() >= LAYOUT_CACHE_LIMIT {
                self.settled_cache.clear();
            }
            self.settled_cache.insert(read_order, Arc::clone(&settled));
            return Some(settled.layout.clone());
        }
        let transform = event.timing.transform;
        let transform_layout_invariant = event.timing.transform_layout_invariant;
        let transform_signature_invariant = event.timing.transform_signature_invariant;
        let has_scroll = event.timing.scroll.is_some();
        let is_banner = matches!(event.timing.scroll, Some(ScrollEffect::Banner { .. }));
        let fade = event.timing.fade;
        let move_spec = event.timing.move_spec;
        let scroll = event.timing.scroll;
        if transform && !transform_layout_invariant {
            // Shaping or glyph positions change every frame; the cached geometry cannot be
            // patched. Still parse the time-dependent state from scratch.
            return self.build_event(index, time_ms).map(|built| built.layout);
        }
        let mut layout = cached.layout.clone();
        layout.index = index;
        if transform {
            let style = match self.styles.get(event.style) {
                Some(style) => style.clone(),
                None => Arc::new(default_style()),
            };
            let spans = &event.spans;
            let mut state = RenderState::new(
                style.clone(),
                self.wrap_style,
                start_ms,
                duration_ms,
                time_ms,
                self.play_res,
            );
            if has_scroll {
                state.detect_collisions = false;
                if is_banner {
                    state.wrap_style = 2;
                }
            }
            let chars = build_chars(
                &mut self.fonts,
                &mut state,
                spans,
                &self.styles,
                &style,
                self.screen_scale_y,
            );
            if !transform_signature_invariant && layout_signature(&chars) != cached.signature {
                return self.build_event(index, time_ms).map(|built| built.layout);
            }
            for (glyph, &char_index) in layout.glyphs.iter_mut().zip(&layout.text_indexes) {
                if let Some(ch) = chars.get(char_index) {
                    apply_style(glyph, ch);
                }
            }
        } else if let Some(fade) = fade {
            let alpha = fade.alpha(elapsed, duration_ms);
            for glyph in &mut layout.glyphs {
                glyph.fade = alpha;
                for (color, &base) in glyph.colors.iter_mut().zip(&glyph.pre_fade_alpha) {
                    color.alpha = crate::state::mult_alpha(base, alpha as u8);
                }
            }
        }

        let (dx, dy) = self.frame_translation_parts(move_spec, scroll, elapsed, duration_ms);
        if dx != 0.0 || dy != 0.0 {
            translate_layout(&mut layout, dx, dy);
        }
        apply_karaoke(
            &mut layout.glyphs,
            &layout.text_indexes,
            &cached.words,
            elapsed,
        );
        Some(layout)
    }

    /// Translation from the event start to `elapsed_ms`, in output pixels.
    ///
    /// libass applies `\move` first, then lets Banner override the horizontal position and
    /// Scroll up/down override the vertical one.
    fn frame_translation_parts(
        &self,
        move_spec: Option<MoveSpec>,
        scroll: Option<ScrollEffect>,
        elapsed: i64,
        duration_ms: i64,
    ) -> (f64, f64) {
        let (mut dx, mut dy) = match move_spec {
            Some(spec) => {
                let (x, y) = spec.position(elapsed, duration_ms);
                (
                    (x - spec.x1) * self.screen_scale_x,
                    (y - spec.y1) * self.screen_scale_y,
                )
            }
            None => (0.0, 0.0),
        };
        if let Some(scroll) = scroll {
            let shift = scroll.shift(elapsed);
            match scroll {
                ScrollEffect::Banner { left_to_right, .. } => {
                    dx = if left_to_right {
                        shift * self.screen_scale_x
                    } else {
                        -shift * self.screen_scale_x
                    };
                }
                ScrollEffect::Vertical { up, .. } => {
                    dy = if up {
                        -shift * self.screen_scale_y
                    } else {
                        shift * self.screen_scale_y
                    };
                }
            }
        }
        (dx, dy)
    }

    fn is_visible(&self, index: usize, time_ms: i64) -> bool {
        self.events
            .get(index)
            .is_some_and(|event| event.start_ms <= time_ms && time_ms < event.end_ms)
    }

    fn device_clip(&self, clip: &ClipState, active: bool) -> Option<Clip> {
        if !active {
            return None;
        }
        let drawing = clip.drawing.as_ref().map(|drawing| ClipDrawing {
            scale: drawing.scale,
            commands: drawing.commands.clone(),
        });
        let rect = clip.drawing.is_none().then(|| {
            let x0 =
                (f64::from(clip.x0) * self.screen_scale_x + self.video_offset_x).round() as i32;
            let y0 =
                (f64::from(clip.y0) * self.screen_scale_y + self.video_offset_y).round() as i32;
            let x1 =
                (f64::from(clip.x1) * self.screen_scale_x + self.video_offset_x).round() as i32;
            let y1 =
                (f64::from(clip.y1) * self.screen_scale_y + self.video_offset_y).round() as i32;
            let x0 = x0.clamp(0, self.width as i32);
            let y0 = y0.clamp(0, self.height as i32);
            let x1 = x1.clamp(0, self.width as i32);
            let y1 = y1.clamp(0, self.height as i32);
            Rect {
                x: x0,
                y: y0,
                width: (x1 - x0).max(0),
                height: (y1 - y0).max(0),
            }
        });
        let inverse = clip
            .drawing
            .as_ref()
            .map_or(clip.inverse, |drawing| drawing.inverse);
        Some(Clip {
            inverse,
            rect,
            drawing,
        })
    }
}

fn layout_signature(chars: &[StyledChar]) -> Vec<LayoutSignature> {
    chars
        .iter()
        .map(|ch| LayoutSignature {
            face: ch.face.as_ref().map_or(u32::MAX, |face| face.order),
            size: ch.size.to_bits(),
            spacing: ch.style.spacing.to_bits(),
            drawing: ch
                .drawing
                .as_ref()
                .map_or(0, |drawing| Arc::as_ptr(drawing) as usize as u64),
            drawing_scale: ch.drawing_scale,
            pbo: ch.pbo.to_bits(),
        })
        .collect()
}

/// Copies the animatable part of a re-parsed character style onto a cached glyph. Positions,
/// advances, face and size come from the cached layout and are known to be unchanged.
fn apply_style(glyph: &mut GlyphLayout, ch: &StyledChar) {
    let style = &ch.style;
    glyph.bold_weight = style.weight();
    glyph.italic = style.italic();
    glyph.underline = style.flags.underline;
    glyph.strikeout = style.flags.strikeout;
    glyph.vertical =
        ch.drawing.is_none() && style.family.starts_with('@') && is_vertical_cjk(ch.ch);
    glyph.scale_x = style.scale_x;
    glyph.scale_y = style.scale_y;
    glyph.rotate_x = style.frx;
    glyph.rotate_y = style.fry;
    glyph.rotate_z = style.frz;
    glyph.shear_x = style.fax;
    glyph.shear_y = style.fay;
    glyph.border_style = style.border_style;
    glyph.border = (style.border_x, style.border_y);
    glyph.shadow = (style.shadow_x, style.shadow_y);
    glyph.blur = style.blur;
    glyph.bevel = style.be;
    glyph.pbo = ch.pbo;
    glyph.colors = style.colors;
    glyph.pre_fade_alpha = [
        style.pre_fade[0].alpha,
        style.pre_fade[1].alpha,
        style.pre_fade[2].alpha,
        style.pre_fade[3].alpha,
    ];
    glyph.fade = style.fade;
}

fn translate_layout(layout: &mut EventLayout, dx: f64, dy: f64) {
    let shift_x = dx.round() as i32;
    let shift_y = dy.round() as i32;
    for glyph in &mut layout.glyphs {
        glyph.x += dx;
        glyph.y += dy;
        if !layout.has_origin {
            glyph.center_x += dx;
            glyph.center_y += dy;
        }
        if let Some(ink) = &mut glyph.ink {
            ink.x += shift_x;
            ink.y += shift_y;
        }
    }
    layout.rect.x += shift_x;
    layout.rect.y += shift_y;
    layout.ink.x += shift_x;
    layout.ink.y += shift_y;
}

struct StyledChar {
    ch: char,
    style: GlyphStyle,
    starts_new_run: bool,
    face: Option<FaceRef>,
    /// Pixel size used for shaping.
    size: f64,
    /// Vector drawing carried by this glyph (`\p`).
    drawing: Option<Arc<Drawing>>,
    drawing_scale: u32,
    pbo: f64,
}

fn build_chars(
    fonts: &mut FontManager,
    state: &mut RenderState,
    spans: &[Span],
    styles: &[Arc<StyleData>],
    event_style: &Arc<StyleData>,
    screen_scale_y: f64,
) -> Vec<StyledChar> {
    let mut chars: Vec<StyledChar> = Vec::new();
    let mut last: Option<GlyphStyle> = None;
    for span in spans {
        // Crafted scripts can carry megabytes of text; bound the per-event glyph list.
        if chars.len() >= 2048 {
            break;
        }
        let mut emit = |ch: char, chars: &mut Vec<StyledChar>, state: &mut RenderState| {
            let style = state.snapshot();
            let starts_new_run = last.as_ref().is_none_or(|last| style.starts_new_run(last));
            last = Some(style.clone());
            // libass carries a font for the `\N` glyph too; it contributes line metrics even
            // though it never gets a bitmap.
            let face = fonts.face_for(&style, if ch == '\n' { ' ' } else { ch });
            let mut size = style.font_size.abs() * screen_scale_y;
            if style.font_size_em
                && let Some(face) = &face
            {
                // CSS sizes the em square. Keep the native libass REAL_DIM
                // raster/shaper contract and compensate per selected face,
                // including cmap fallbacks with different vertical metrics.
                size /= fonts.em_ratio(face).filter(|r| *r > 0.0).unwrap_or(1.0);
            }
            chars.push(StyledChar {
                ch,
                style,
                starts_new_run,
                face,
                size,
                drawing: None,
                drawing_scale: 0,
                pbo: 0.0,
            });
            // libass clears the karaoke marker after emitting the glyph that carries it.
            state.effect_kind = EffectKind::None;
            state.effect_timing = 0;
            state.effect_skip_timing = 0;
            state.reset_effect = false;
        };
        // `\p` switches to vector drawing text: the literal run is one object that occupies the
        // width of its control box, exactly like libass's object-replacement glyph.
        if state.drawing_scale > 0 {
            match span {
                Span::Text(text) => {
                    if let Some(drawing) = fonts.drawing(text) {
                        let style = state.snapshot();
                        let starts_new_run =
                            last.as_ref().is_none_or(|last| style.starts_new_run(last));
                        last = Some(style.clone());
                        let face = fonts.face_for(&style, ' ');
                        chars.push(StyledChar {
                            ch: '\u{fffc}',
                            style,
                            starts_new_run,
                            face,
                            size: 0.0,
                            drawing: Some(drawing),
                            drawing_scale: state.drawing_scale,
                            pbo: state.pbo,
                        });
                        state.effect_kind = EffectKind::None;
                        state.effect_timing = 0;
                        state.effect_skip_timing = 0;
                        state.reset_effect = false;
                    }
                }
                Span::Tags(tags) => state.apply_tags(tags, 1.0, styles, event_style),
                Span::Break(_) | Span::HardSpace => {}
            }
            continue;
        }
        match span {
            Span::Text(text) => {
                for ch in text.chars() {
                    emit(ch, &mut chars, state);
                }
            }
            Span::HardSpace => emit('\u{00a0}', &mut chars, state),
            Span::Break(rpv_ass::LineBreak::Hard) => emit('\n', &mut chars, state),
            Span::Break(rpv_ass::LineBreak::Soft) => {
                if state.wrap_style == 2 {
                    emit('\n', &mut chars, state);
                } else {
                    emit(' ', &mut chars, state);
                }
            }
            Span::Tags(tags) => state.apply_tags(tags, 1.0, styles, event_style),
        }
    }
    chars
}

#[derive(Clone, Copy, Debug, Default)]
struct BBox {
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
}

fn base_point(bbox: &BBox, alignment: i32) -> (f64, f64) {
    let x = match alignment & 3 {
        1 => bbox.x_min,
        3 => bbox.x_max,
        _ => (bbox.x_max + bbox.x_min) / 2.0,
    };
    let y = match alignment & 12 {
        4 => bbox.y_min,
        8 => (bbox.y_max + bbox.y_min) / 2.0,
        _ => bbox.y_max,
    };
    (x, y)
}

struct LineShape {
    runs: Vec<ShapedRun>,
    /// Per-character resolved UAX #9 embedding level, indexed by the event's character index.
    levels: Vec<u8>,
    /// Per-character advance including `\fsp`, indexed by the event's character index.
    char_widths: Vec<f64>,
    /// Per-character ink extent, relative to the character's pen, indexed by character index.
    char_ink: Vec<Option<(f64, f64)>>,
}

struct ShapedRun {
    level: u8,
    start_char: usize,
    end_char: usize,
    glyphs: Vec<RunGlyph>,
}

struct RunGlyph {
    char_index: usize,
    glyph_id: u32,
    face: FaceRef,
    size: f64,
    offset_x: f64,
    offset_y: f64,
    advance: f64,
    drawing: Option<Arc<Drawing>>,
    drawing_scale: u32,
    pbo: f64,
}

#[derive(Clone)]
struct PlacedGlyph {
    char_index: usize,
    glyph_id: u32,
    face: FaceRef,
    size: f64,
    x: f64,
    offset_x: f64,
    offset_y: f64,
    advance: f64,
    drawing: Option<Arc<Drawing>>,
    drawing_scale: u32,
    pbo: f64,
}

/// libass divides drawing coordinates by `2^(\p - 1)`.
fn drawing_unit(scale: u32) -> f64 {
    let shift = scale.saturating_sub(1).min(60);
    1.0 / (1u64 << shift) as f64
}

struct ExplicitLine {
    /// Indexes of drawable characters, excluding the terminating `\N`.
    content: Vec<usize>,
    /// The `\N` that ends this line. libass keeps it as glyph whose metrics belong to the line.
    terminator: Option<usize>,
}

fn explicit_lines(chars: &[StyledChar]) -> Vec<ExplicitLine> {
    let mut lines = Vec::new();
    let mut content = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        if ch.ch == '\n' {
            lines.push(ExplicitLine {
                content: std::mem::take(&mut content),
                terminator: Some(index),
            });
        } else {
            content.push(index);
        }
    }
    lines.push(ExplicitLine {
        content,
        terminator: None,
    });
    lines
}

fn shape_line(
    fonts: &mut FontManager,
    chars: &[StyledChar],
    indexes: &[usize],
    base_rtl: bool,
    screen_scale_x: f64,
    kerning: bool,
) -> LineShape {
    let line_chars: Vec<char> = indexes.iter().map(|&idx| chars[idx].ch).collect();
    let levels = crate::bidi::resolve_levels(&line_chars, base_rtl);
    let mut full_levels = vec![0u8; chars.len()];
    for (&idx, &lvl) in indexes.iter().zip(&levels) {
        full_levels[idx] = lvl;
    }
    let scripts = resolved_scripts(chars);
    let mut runs: Vec<ShapedRun> = Vec::new();
    let mut char_widths: Vec<f64> = vec![0.0; chars.len()];
    // libass wraps with the glyph ink box (`bbox.x_min/x_max + pos.x`), not the pen advance.
    // Offsets here are relative to the character's first pen position, so the wrap stage can
    // add them to the running pen it already computes from `char_widths`.
    let mut char_ink: Vec<Option<(f64, f64)>> = vec![None; chars.len()];
    let mut char_first_pen: Vec<Option<f64>> = vec![None; chars.len()];
    let mut pen = 0.0f64;
    let mut i = 0;
    while i < indexes.len() {
        let start = i;
        let first = &chars[indexes[i]];
        let level = levels[i];
        i += 1;
        while i < indexes.len() {
            let previous = &chars[indexes[i - 1]];
            let current = &chars[indexes[i]];
            // Keep Arabic/Syriac/NKo/Mandaic contextual joining intact across inline style tags
            // when face, size, level, script, and letter spacing match.
            let join_across_tag = scripts[indexes[i]] == 5
                && scripts[indexes[i - 1]] == 5
                && previous.style.spacing == 0.0;
            if levels[i] != level
                || (current.starts_new_run && !join_across_tag)
                || current.face != previous.face
                || current.size != previous.size
                || current.drawing.is_some()
                || previous.drawing.is_some()
                || scripts[indexes[i]] != scripts[indexes[i - 1]]
                || current.style.spacing != 0.0
            {
                break;
            }
            i += 1;
        }
        let run_chars = &indexes[start..i];
        let Some(face) = first.face.clone() else {
            continue;
        };
        let mut glyphs = Vec::with_capacity(run_chars.len());
        if let Some(drawing) = &first.drawing {
            let style = &first.style;
            let unit = drawing_unit(first.drawing_scale);
            let advance = (drawing.advance * style.scale_x * unit * screen_scale_x * 64.0)
                .round_ties_even()
                / 64.0;
            let char_index = run_chars[0];
            char_widths[char_index] += advance;
            let first_pen = *char_first_pen[char_index].get_or_insert(pen);
            let scale = style.scale_x * unit * screen_scale_x;
            let ink_left = drawing.bbox.0 * scale;
            let ink_right = drawing.bbox.2 * scale;
            let relative = pen - first_pen;
            let (left, right) = (
                relative + ink_left.min(ink_right),
                relative + ink_left.max(ink_right),
            );
            match &mut char_ink[char_index] {
                Some(entry) => {
                    entry.0 = entry.0.min(left);
                    entry.1 = entry.1.max(right);
                }
                slot @ None => *slot = Some((left, right)),
            }
            pen += advance;
            glyphs.push(RunGlyph {
                char_index,
                glyph_id: 0,
                face,
                size: 0.0,
                offset_x: 0.0,
                offset_y: 0.0,
                advance,
                drawing: Some(drawing.clone()),
                drawing_scale: first.drawing_scale,
                pbo: first.pbo,
            });
            runs.push(ShapedRun {
                level,
                start_char: run_chars[0],
                end_char: *run_chars.last().unwrap(),
                glyphs,
            });
            continue;
        }
        let mut text = String::with_capacity(run_chars.len());
        let mut cluster_starts: Vec<(usize, usize)> = Vec::with_capacity(run_chars.len());
        for &index in run_chars {
            let ch = chars[index].ch;
            if crate::bidi::is_bidi_control(ch) {
                continue;
            }
            cluster_starts.push((text.len(), index));
            text.push(ch);
        }
        if text.is_empty() {
            continue;
        }
        let size = first.size;
        let rtl = level % 2 == 1;
        let spacing_enabled = first.style.spacing != 0.0;
        let shaped = fonts.shape(&face, &text, rtl, spacing_enabled, kerning);
        let size_scale = size / 256.0;
        for glyph in shaped {
            let char_index = cluster_starts
                .iter()
                .rev()
                .find(|(byte, _)| *byte <= glyph.cluster as usize)
                .map(|&(_, index)| index)
                .unwrap_or(run_chars[0]);
            let style = &chars[char_index].style;
            // libass rounds the shaped advance to 26.6 first and adds the already-rounded
            // letter spacing afterwards (`info->advance.x` then `cluster_advance.x +=
            // hspacing_scaled`), so both roundings are `lrint` ties-to-even.
            let advance = ((glyph.advance_x * size_scale) * style.scale_x * 64.0).round_ties_even()
                / 64.0
                + (style.spacing * screen_scale_x * style.scale_x * 64.0).round_ties_even() / 64.0;
            let offset_x =
                (glyph.offset_x * size_scale * style.scale_x * 64.0).round_ties_even() / 64.0;
            let offset_y =
                (glyph.offset_y * size_scale * style.scale_y * 64.0).round_ties_even() / 64.0;
            char_widths[char_index] += advance;
            let first_pen = *char_first_pen[char_index].get_or_insert(pen);
            let (mut ink_left, mut ink_right) = (0.0, 0.0);
            if let Some(bounds) = fonts.bounds(&face, glyph.glyph_id, size) {
                let a = offset_x + bounds.x_min * style.scale_x;
                let b = offset_x + bounds.x_max * style.scale_x;
                ink_left = a.min(b);
                ink_right = a.max(b);
            }
            let relative = pen - first_pen;
            let (left, right) = (relative + ink_left, relative + ink_right);
            match &mut char_ink[char_index] {
                Some(entry) => {
                    entry.0 = entry.0.min(left);
                    entry.1 = entry.1.max(right);
                }
                slot @ None => *slot = Some((left, right)),
            }
            pen += advance;
            glyphs.push(RunGlyph {
                char_index,
                glyph_id: glyph.glyph_id,
                face: face.clone(),
                size,
                offset_x,
                offset_y,
                advance,
                drawing: None,
                drawing_scale: 0,
                pbo: 0.0,
            });
        }
        runs.push(ShapedRun {
            level,
            start_char: run_chars[0],
            end_char: *run_chars.last().unwrap(),
            glyphs,
        });
    }
    LineShape {
        runs,
        levels: full_levels,
        char_widths,
        char_ink,
    }
}

fn is_vertical_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

fn is_cjk_or_thai_break(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0E00..=0x0E7F
            | 0x3000..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

fn is_no_break_before(ch: char) -> bool {
    matches!(
        ch,
        '。' | '、'
            | '，'
            | '．'
            | '！'
            | '？'
            | '：'
            | '；'
            | '）'
            | '」'
            | '』'
            | '】'
            | '》'
            | '〉'
            | '］'
            | '｝'
            | 'ー'
            | '々'
            | 'ぁ'
            | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | '!'
            | '?'
            | '.'
            | ','
            | ':'
            | ';'
            | ')'
            | ']'
            | '}'
    )
}

fn is_no_break_after(ch: char) -> bool {
    matches!(
        ch,
        '（' | '「' | '『' | '【' | '《' | '〈' | '［' | '｛' | '(' | '[' | '{'
    )
}

fn can_break_before_cjk(prev: char, curr: char) -> bool {
    prev != ' '
        && curr != ' '
        && (is_cjk_or_thai_break(prev) || is_cjk_or_thai_break(curr))
        && !is_no_break_after(prev)
        && !is_no_break_before(curr)
}

/// Wraps one explicit line into `(start, end)` positions of `indexes`.
fn wrap_line(
    chars: &[StyledChar],
    indexes: &[usize],
    widths: &[f64],
    ink: &[(f64, f64)],
    max_width: f64,
    wrap_style: u8,
) -> Vec<(usize, usize)> {
    if indexes.is_empty() {
        return vec![];
    }
    if wrap_style == 2 {
        return vec![(0, indexes.len())];
    }
    // Absolute pen positions; `ink[i]` is the glyph box relative to that pen, like libass's
    // `bbox.x_min/x_max + pos.x`.
    let mut pens = vec![0.0f64; indexes.len() + 1];
    for i in 0..indexes.len() {
        pens[i + 1] = pens[i] + widths[i];
    }
    let left = |i: usize| pens[i] + ink[i].0;
    let right = |i: usize| pens[i] + ink[i].1;

    let mut breaks = vec![false; indexes.len()];
    // Stores the start index of the next line at the most recent valid break opportunity.
    let mut last_break_next: Option<usize> = None;
    let mut line_start = 0usize;
    for i in 0..indexes.len() {
        let ch = chars[indexes[i]].ch;
        let is_space = ch == ' ';
        if i > line_start && can_break_before_cjk(chars[indexes[i - 1]].ch, ch) {
            last_break_next = Some(i);
        }
        let next_start = if right(i) - left(line_start) >= max_width
            && !is_space
            && wrap_style != 2
            && last_break_next.is_some_and(|pos| pos > line_start && pos <= i)
        {
            last_break_next
        } else {
            None
        };
        if let Some(pos) = next_start {
            breaks[pos] = true;
            last_break_next = None;
            line_start = pos;
        }
        if is_space && i + 1 < indexes.len() {
            last_break_next = Some(i + 1);
        }
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (i, &linebreak) in breaks.iter().enumerate() {
        if linebreak {
            lines.push((start, i));
            start = i;
        }
    }
    if start < indexes.len() {
        lines.push((start, indexes.len()));
    }
    if wrap_style != 1 {
        rebalance_lines(
            &mut lines, chars, indexes, ink, &pens, max_width, wrap_style,
        );
    }
    lines
}

/// Port of libass's `wrap_lines_rebalance`: move the last word (or CJK/Thai unit) of a line down
/// while that makes the two lines better balanced (`wrap_style == 0` prefers top wider,
/// `wrap_style == 3` prefers bottom wider within `max_width`).
fn rebalance_lines(
    lines: &mut [(usize, usize)],
    chars: &[StyledChar],
    indexes: &[usize],
    ink: &[(f64, f64)],
    pens: &[f64],
    max_width: f64,
    wrap_style: u8,
) {
    let left = |i: usize| pens[i] + ink[i].0;
    let right = |i: usize| pens[i] + ink[i].1;
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..lines.len().saturating_sub(1) {
            let (start1, end1) = lines[i];
            let (start2, end2) = lines[i + 1];
            let mut content_end = end1;
            while content_end > start1 && chars[indexes[content_end - 1]].ch == ' ' {
                content_end -= 1;
            }
            if content_end <= start1 + 1 {
                continue;
            }
            let e1_old = content_end - 1;
            // Find the last break boundary inside `start1..content_end`: either a space or a
            // valid CJK/Thai character boundary.
            let mut break_split: Option<(usize, usize)> = None;
            for pos in (start1 + 1..content_end).rev() {
                if chars[indexes[pos - 1]].ch == ' ' {
                    break_split = Some((pos - 1, pos));
                    break;
                }
                if can_break_before_cjk(chars[indexes[pos - 1]].ch, chars[indexes[pos]].ch) {
                    break_split = Some((pos, pos));
                    break;
                }
            }
            let Some((new_end1, word)) = break_split else {
                continue;
            };
            if word >= content_end {
                continue;
            }
            let mut e1 = new_end1.saturating_sub(1).max(start1);
            while e1 > start1 && chars[indexes[e1]].ch == ' ' {
                e1 -= 1;
            }
            let mut content_end2 = end2;
            while content_end2 > start2 && chars[indexes[content_end2 - 1]].ch == ' ' {
                content_end2 -= 1;
            }
            let e2 = content_end2.saturating_sub(1).max(start2);
            let l1 = right(e1_old) - left(start1);
            let l2 = right(e2) - left(start2);
            let l1_new = right(e1) - left(start1);
            let l2_new = right(e2) - left(word);
            let diff = |a: f64, b: f64| (a - b).abs();
            let better = if wrap_style == 3 {
                l2_new <= max_width
                    && (diff(l1_new, l2_new) < diff(l1, l2)
                        || (l1 > l2 && l2_new >= l1_new && l1_new > 0.0))
            } else {
                diff(l1_new, l2_new) < diff(l1, l2)
            };
            if better {
                lines[i] = (start1, new_end1);
                lines[i + 1] = (word, end2);
                changed = true;
                break;
            }
        }
    }
}

struct PlacedLine {
    glyphs: Vec<PlacedGlyph>,
}

struct VisualRun<'a> {
    level: u8,
    glyphs: Vec<&'a RunGlyph>,
}

/// Reorders runs into visual order (UAX #9 L1 then L2) and places the glyphs of one wrapped line.
fn place_line(
    shape: &LineShape,
    chars: &[StyledChar],
    segment: &[usize],
    line_rtl: bool,
) -> PlacedLine {
    if segment.is_empty() {
        return PlacedLine { glyphs: vec![] };
    }
    let segment_start = segment[0];
    let segment_end = *segment.last().unwrap();
    let mut skipped = Vec::new();
    let mut first = 0;
    while first < segment.len() && chars[segment[first]].ch == ' ' {
        skipped.push(segment[first]);
        first += 1;
    }
    let mut last = segment.len();
    while last > first && chars[segment[last - 1]].ch == ' ' {
        skipped.push(segment[last - 1]);
        last -= 1;
    }

    let base_level = u8::from(line_rtl);
    let seg_chars: Vec<char> = segment.iter().map(|&idx| chars[idx].ch).collect();
    let mut seg_levels: Vec<u8> = segment.iter().map(|&idx| shape.levels[idx]).collect();
    crate::bidi::apply_l1(&seg_chars, &mut seg_levels, base_level);
    let l1_level = |char_index: usize, fallback: u8| -> u8 {
        segment
            .binary_search(&char_index)
            .ok()
            .map_or(fallback, |pos| seg_levels[pos])
    };

    let mut runs: Vec<VisualRun<'_>> = Vec::new();
    for run in shape
        .runs
        .iter()
        .filter(|run| run.end_char >= segment_start && run.start_char <= segment_end)
    {
        let kept: Vec<&RunGlyph> = run
            .glyphs
            .iter()
            .filter(|g| {
                g.char_index >= segment_start
                    && g.char_index <= segment_end
                    && !skipped.contains(&g.char_index)
            })
            .collect();
        if kept.is_empty() {
            continue;
        }
        if kept
            .iter()
            .all(|g| l1_level(g.char_index, run.level) == run.level)
        {
            runs.push(VisualRun {
                level: run.level,
                glyphs: kept,
            });
            continue;
        }
        // L1 changed one or more glyphs (e.g. trailing tab/ideographic space/isolate control)
        // to the paragraph base level. Split into logical sub-runs by ascending char index while
        // keeping HarfRust's exact glyph order inside each sub-run.
        let mut ordered: Vec<(usize, usize, u8, &RunGlyph)> = kept
            .into_iter()
            .enumerate()
            .map(|(orig_pos, g)| (g.char_index, orig_pos, l1_level(g.char_index, run.level), g))
            .collect();
        ordered.sort_by_key(|&(char_idx, orig_pos, _, _)| (char_idx, orig_pos));
        let mut i = 0;
        while i < ordered.len() {
            let sub_level = ordered[i].2;
            let start = i;
            while i < ordered.len() && ordered[i].2 == sub_level {
                i += 1;
            }
            let mut sub: Vec<(usize, &RunGlyph)> = ordered[start..i]
                .iter()
                .map(|&(_, orig_pos, _, g)| (orig_pos, g))
                .collect();
            sub.sort_by_key(|&(orig_pos, _)| orig_pos);
            runs.push(VisualRun {
                level: sub_level,
                glyphs: sub.into_iter().map(|(_, g)| g).collect(),
            });
        }
    }

    let max_level = runs.iter().map(|run| run.level).max().unwrap_or(0);
    for level in (1..=max_level).rev() {
        let mut i = 0;
        while i < runs.len() {
            if runs[i].level >= level {
                let start = i;
                while i < runs.len() && runs[i].level >= level {
                    i += 1;
                }
                runs[start..i].reverse();
            } else {
                i += 1;
            }
        }
    }
    let mut pen = 0.0f64;
    let mut glyphs = Vec::new();
    for run in runs {
        for glyph in run.glyphs {
            glyphs.push(PlacedGlyph {
                char_index: glyph.char_index,
                glyph_id: glyph.glyph_id,
                face: glyph.face.clone(),
                size: glyph.size,
                x: pen + glyph.offset_x,
                offset_x: glyph.offset_x,
                offset_y: glyph.offset_y,
                advance: glyph.advance,
                drawing: glyph.drawing.clone(),
                drawing_scale: glyph.drawing_scale,
                pbo: glyph.pbo,
            });
            pen += glyph.advance;
        }
    }
    PlacedLine { glyphs }
}

/// Script of every character in the event, with libass's `ass_shaper_determine_script`
/// context rule: a common or inherited character (space, punctuation, digits, combining marks)
/// takes the script of the closest strong character before it in the whole event, or the first
/// one after it when nothing strong precedes it. libass splits shaping runs only where this
/// resolved script changes, so `Clown"` stays one run and the font's pair positioning between
/// `n` and `"` applies; splitting at every common character dropped those adjustments.
fn resolved_scripts(chars: &[StyledChar]) -> Vec<u8> {
    let mut scripts: Vec<u8> = chars.iter().map(|ch| script_of(ch.ch)).collect();
    let mut last = 0u8;
    for script in &mut scripts {
        if *script == 0 {
            *script = last;
        } else {
            last = *script;
        }
    }
    let mut next = 0u8;
    for script in scripts.iter_mut().rev() {
        if *script == 0 {
            *script = next;
        } else {
            next = *script;
        }
    }
    scripts
}

fn script_of(ch: char) -> u8 {
    match ch as u32 {
        0x0041..=0x024F | 0x1D00..=0x1DBF | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF => {
            1
        } // Latin
        0x0370..=0x03FF | 0x1F00..=0x1FFF => 2, // Greek
        0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => 3, // Cyrillic
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => 4, // Hebrew
        0x0600..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => 5, // Arabic / Syriac / Thaana
        0x0900..=0x0DFF => 6,                   // Indic
        0x0E00..=0x0E7F => 7,                   // Thai
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF => {
            8
        } // Hangul
        0x3040..=0x30FF | 0x31F0..=0x31FF => 9, // Hiragana / Katakana
        0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => 10, // Han
        0x0530..=0x058F => 11,                  // Armenian
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => 12, // Georgian
        0x1200..=0x139F => 13,                  // Ethiopic
        0x0E80..=0x0EFF => 14,                  // Lao
        0x0F00..=0x0FFF => 15,                  // Tibetan
        0x1000..=0x109F => 16,                  // Myanmar
        0x1780..=0x17FF => 17,                  // Khmer
        0x3100..=0x312F | 0x31A0..=0x31BF => 18, // Bopomofo
        _ => 0,
    }
}

fn karaoke_words(chars: &[StyledChar]) -> Vec<Option<KaraokeWord>> {
    let mut words = vec![None; chars.len()];
    let mut timing = 0i64;
    let mut skip = 0i64;
    let mut effect = EffectKind::None;
    let mut last_boundary: Option<usize> = None;
    let mut has_reset = false;
    for i in 0..=chars.len() {
        if i < chars.len() && !chars[i].starts_new_run {
            if chars[i].style.reset_effect {
                has_reset = true;
                skip = 0;
            }
            skip += i64::from(chars[i].style.effect_skip_timing);
            continue;
        }
        let Some(start) = last_boundary else {
            last_boundary = Some(i);
            continue;
        };
        let end = i;
        last_boundary = Some(i);
        if chars[start].style.effect_kind != EffectKind::None {
            effect = chars[start].style.effect_kind;
        }
        if effect == EffectKind::None {
            continue;
        }
        if chars[start].style.reset_effect {
            timing = 0;
        }
        let start_ms = timing + i64::from(chars[start].style.effect_skip_timing);
        let mut end_ms = start_ms + i64::from(chars[start].style.effect_timing);
        timing = if has_reset { 0 } else { end_ms } + skip;
        skip = 0;
        has_reset = false;
        if effect != EffectKind::KaraokeFill {
            end_ms = start_ms;
        }
        let word = KaraokeWord {
            index: start,
            start_ms,
            end_ms,
            effect_kind: effect,
        };
        for slot in &mut words[start..end] {
            *slot = Some(word.clone());
        }
    }
    words
}

#[derive(Clone)]
struct KaraokeWord {
    index: usize,
    start_ms: i64,
    end_ms: i64,
    effect_kind: EffectKind,
}

fn apply_karaoke(
    glyphs: &mut [GlyphLayout],
    text_indexes: &[usize],
    words: &[Option<KaraokeWord>],
    now_ms: i64,
) {
    let mut bounds: HashMap<usize, (f64, f64)> = HashMap::new();
    for (index, glyph) in glyphs.iter().enumerate() {
        let Some(word) = words.get(text_indexes[index]).and_then(Option::as_ref) else {
            continue;
        };
        let entry = bounds
            .entry(word.index)
            .or_insert((f64::INFINITY, f64::NEG_INFINITY));
        entry.0 = entry.0.min(glyph.x);
        entry.1 = entry.1.max(glyph.x + glyph.advance);
    }
    for (index, glyph) in glyphs.iter_mut().enumerate() {
        let Some(word) = words.get(text_indexes[index]).and_then(Option::as_ref) else {
            continue;
        };
        let kind = match word.effect_kind {
            EffectKind::Karaoke => KaraokeKind::Instant,
            EffectKind::KaraokeFill => KaraokeKind::Sweep,
            EffectKind::KaraokeOutline => KaraokeKind::Outline,
            EffectKind::None => continue,
        };
        let progress = if word.end_ms > word.start_ms {
            ((now_ms - word.start_ms) as f64 / (word.end_ms - word.start_ms) as f64).clamp(0.0, 1.0)
        } else if now_ms >= word.start_ms {
            1.0
        } else {
            0.0
        };
        // Read the rotation from the glyph, not from the word: a `\t(\frz...)` can change the
        // sweep direction after the cached layout was built.
        let frz = glyph.rotate_z.rem_euclid(360.0);
        let (word_left, word_right) = bounds
            .get(&word.index)
            .copied()
            .unwrap_or((glyph.x, glyph.x + glyph.advance));
        glyph.karaoke = Karaoke {
            kind: Some(kind),
            progress,
            reversed: frz > 90.0 && frz < 270.0,
            word_left,
            word_right,
        };
    }
}

fn glyph_ink_rect(
    bounds: GlyphBounds,
    x: f64,
    y: f64,
    style: &GlyphStyle,
    center: (f64, f64),
    scale_x: f64,
    scale_y: f64,
) -> Rect {
    let corners = [
        (bounds.x_min, bounds.y_min),
        (bounds.x_min, bounds.y_max),
        (bounds.x_max, bounds.y_min),
        (bounds.x_max, bounds.y_max),
    ];
    // libass projects frx/fry with a perspective camera; for an axis-aligned box the outline
    // extents follow cos() closely, and the report lists the exact 3D cases we do not match.
    let flatten_x = style.fry.to_radians().cos().abs().max(0.01);
    let flatten_y = style.frx.to_radians().cos().abs().max(0.01);
    let cos_z = style.frz.to_radians().cos();
    let sin_z = style.frz.to_radians().sin();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (gx, gy) in corners {
        let local_x = gx * scale_x * flatten_x + style.fax * gy * scale_y;
        let local_y = -gy * scale_y * flatten_y + style.fay * gx * scale_x;
        let px = x + local_x;
        let py = y + local_y;
        let (px, py) = if style.frz == 0.0 {
            (px, py)
        } else {
            (
                center.0 + cos_z * (px - center.0) - sin_z * (py - center.1),
                center.1 + sin_z * (px - center.0) + cos_z * (py - center.1),
            )
        };
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    Rect {
        x: min_x.floor() as i32,
        y: min_y.floor() as i32,
        width: (max_x.ceil() - min_x.floor()) as i32,
        height: (max_y.ceil() - min_y.floor()) as i32,
    }
}

/// Adds the one-pixel rasterizer safety margin on the far sides before tile alignment.
fn safety_margin(rect: Rect) -> Rect {
    Rect {
        width: rect.width + 2,
        height: rect.height + 2,
        ..rect
    }
}

/// Rounds a bitmap box up to libass's 16-pixel allocation unit, growing right and down.
fn pad_bitmap(rect: Rect) -> Rect {
    Rect {
        width: (rect.width + 15) / 16 * 16,
        height: (rect.height + 15) / 16 * 16,
        ..rect
    }
}

/// libass quantizes shadow offsets to half pixels and shifts the bitmap by whole pixels.
fn shift_box(rect: Rect, dx: f64, dy: f64) -> Rect {
    let quantize = |value: f64| ((value * 2.0).round() / 2.0).floor() as i32;
    Rect {
        x: rect.x + quantize(dx),
        y: rect.y + quantize(dy),
        ..rect
    }
}

fn expand(rect: Rect, x: f64, y: f64) -> Rect {
    let x0 = rect.x as f64 - x;
    let y0 = rect.y as f64 - y;
    let x1 = rect.x as f64 + rect.width as f64 + x;
    let y1 = rect.y as f64 + rect.height as f64 + y;
    Rect {
        x: x0.floor() as i32,
        y: y0.floor() as i32,
        width: (x1.ceil() - x0.floor()) as i32,
        height: (y1.ceil() - y0.floor()) as i32,
    }
}

fn be_padding(be: u8) -> u8 {
    match be {
        0..=3 => be,
        4..=7 => 4,
        8 => 5,
        n => ((3.0 * (0.5 * f64::from(n.min(127))).sqrt()).ceil() as u32 + 2).min(255) as u8,
    }
}

fn fit_rect(rect: &mut Rect, used: &mut Vec<Rect>, direction: i32) -> i32 {
    let mut shift = 0;
    if direction > 0 {
        for fixed in used.iter() {
            if !rect.shift_y(shift).intersects(fixed) {
                continue;
            }
            shift = (fixed.y + fixed.height).saturating_sub(rect.y);
        }
    } else {
        for fixed in used.iter().rev() {
            if !rect.shift_y(shift).intersects(fixed) {
                continue;
            }
            shift = fixed.y.saturating_sub(rect.y + rect.height);
        }
    }
    used.push(rect.shift_y(shift));
    used.sort_by_key(|rect| rect.y);
    shift
}

impl LayoutEngine {
    pub(crate) fn push_event(&mut self, packet: &rpv_ass::PacketEvent) -> bool {
        let event = &packet.event;
        let read_order = packet.read_order as usize;
        if event.kind != rpv_ass::EventKind::Dialogue
            || packet.end_ms <= packet.start_ms
            || self.events.iter().any(|old| old.read_order == read_order)
        {
            return false;
        }
        self.append_event(packet);
        self.invalidate_events();
        true
    }

    fn append_event(&mut self, packet: &rpv_ass::PacketEvent) {
        let event = &packet.event;
        let read_order = packet.read_order as usize;
        self.events.push(EventData {
            layer: event.layer,
            start_ms: packet.start_ms,
            end_ms: packet.end_ms,
            read_order,
            spans: event.spans.clone(),
            style: crate::state::find_style_index(&self.styles, &event.style).unwrap_or(usize::MAX),
            margin_l: event.margin_l,
            margin_r: event.margin_r,
            margin_v: event.margin_v,
            dynamic: dynamic_event(&event.spans)
                || ScrollEffect::parse(&event.effect, self.play_res, self.layout_res).is_some(),
            timing: timing_of_ms(
                event,
                packet.end_ms - packet.start_ms,
                self.play_res,
                self.layout_res,
            ),
        });
    }

    pub(crate) fn sync_events(&mut self, packets: &[&rpv_ass::PacketEvent]) -> bool {
        let valid = |packet: &&rpv_ass::PacketEvent| {
            packet.event.kind == rpv_ass::EventKind::Dialogue && packet.end_ms > packet.start_ms
        };
        let wanted: HashSet<_> = packets
            .iter()
            .filter(|p| valid(p))
            .map(|p| p.read_order as usize)
            .collect();
        let before = self.events.len();
        self.events.retain(|e| wanted.contains(&e.read_order));
        let mut seen: HashSet<_> = self.events.iter().map(|e| e.read_order).collect();
        let mut changed = before != self.events.len();
        for packet in packets.iter().filter(|p| valid(p)) {
            if seen.insert(packet.read_order as usize) {
                self.append_event(packet);
                changed = true;
            }
        }
        if changed {
            self.event_cache.retain(|ro, _| wanted.contains(ro));
            self.settled_cache.retain(|ro, _| wanted.contains(ro));
            self.invalidate_events();
        }
        changed
    }

    fn invalidate_events(&mut self) {
        self.time_index = TimeIndex::new(&self.events);
        self.has_layout = false;
        self.last_time_ms = None;
    }

    pub(crate) fn clear_events(&mut self) {
        self.events.clear();
        self.time_index = TimeIndex::new(&self.events);
        self.last_visible.clear();
        self.last_time_ms = None;
        self.has_layout = false;
        self.event_cache.clear();
        self.settled_cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: yes\nWrapStyle: {wrap}\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\nStyle: Other,Arial,20,&H000000FF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

    fn has_arial() -> bool {
        Path::new("/usr/share/fonts/msttcore/arial.ttf").exists()
    }

    fn renderer(text: &str, wrap: u8) -> LayoutEngine {
        let script = rpv_ass::parse_script(&text.replace("{wrap}", &wrap.to_string()));
        let mut engine = LayoutEngine::new(&script, FontSelector::new(&[], &[]));
        engine.set_frame_size(384, 288, 384, 288);
        engine
    }

    fn event(text: &str, wrap: u8) -> LayoutEngine {
        let script = format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{text}");
        renderer(&script, wrap)
    }

    fn one(renderer: &mut LayoutEngine, time: i64) -> EventLayout {
        renderer.layout(time).events.into_iter().next().unwrap()
    }

    fn line_count(event: &EventLayout) -> usize {
        let mut ys: Vec<i32> = event
            .glyphs
            .iter()
            .map(|glyph| glyph.y.round() as i32)
            .collect();
        ys.sort_unstable();
        ys.dedup();
        ys.len()
    }

    #[test]
    fn wrap_styles_zero_and_three_wrap_and_two_does_not() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let text = "word word word word word word word word word word word";
        for style in [0u8, 3] {
            let mut renderer = event(text, style);
            let layout = one(&mut renderer, 1500);
            assert!(line_count(&layout) > 1, "style {style}: {layout:?}");
        }
        let mut renderer = event(text, 2);
        let layout = one(&mut renderer, 1500);
        assert_eq!(line_count(&layout), 1);
    }

    #[test]
    fn wrap_style_one_keeps_the_naive_break_while_zero_rebalances() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        // A short last word makes the naive first line overflow badly; rebalancing moves it.
        let text = "aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd x";
        let mut naive = event(text, 1);
        let mut smart = event(text, 0);
        let naive = one(&mut naive, 1500);
        let smart = one(&mut smart, 1500);
        let width = |event: &EventLayout| event.rect.width;
        assert_ne!(
            width(&naive),
            width(&smart),
            "naive {:?} smart {:?}",
            naive.rect,
            smart.rect
        );
    }

    #[test]
    fn soft_break_is_a_break_only_with_wrap_style_two() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut two = event(r"first\nsecond", 2);
        assert_eq!(line_count(&one(&mut two, 1500)), 2);
        let mut zero = event(r"first\nsecond", 0);
        assert_eq!(line_count(&one(&mut zero, 1500)), 1);
        let mut hard = event(r"first\Nsecond", 0);
        assert_eq!(line_count(&one(&mut hard, 1500)), 2);
    }

    fn event_with_info(text: &str, info: &str) -> LayoutEngine {
        let script = format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{text}")
            .replace(
                "ScaledBorderAndShadow: yes",
                &format!("ScaledBorderAndShadow: yes\n{info}"),
            )
            .replace("{wrap}", "0");
        let script = rpv_ass::parse_script(&script);
        let mut engine = LayoutEngine::new(&script, FontSelector::new(&[], &[]));
        engine.set_frame_size(384, 288, 384, 288);
        engine
    }

    #[test]
    fn kerning_header_controls_advances_like_libass() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        // libass defaults `Kerning` to off when the header is absent (track->Kerning is zero);
        // `Kerning: yes` enables the GPOS `kern` feature and Arial's AV pair tightens.
        let mut off = event_with_info("AV", "");
        let off = one(&mut off, 1500);
        let mut on = event_with_info("AV", "Kerning: yes");
        let on = one(&mut on, 1500);
        assert_eq!((off.glyphs.len(), on.glyphs.len()), (2, 2));
        let gap = |layout: &EventLayout| layout.glyphs[1].x - layout.glyphs[0].x;
        assert!(
            gap(&on) < gap(&off) - 0.1,
            "kerning off {} should be wider than on {}",
            gap(&off),
            gap(&on)
        );
    }

    #[test]
    fn punctuation_shapes_in_the_latin_run_like_libass() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        // libass gives common characters (punctuation, spaces, digits) the script of their
        // neighbour and shapes `T.` as one Latin run, so Arial's T/period pair tightens with
        // `Kerning: yes`. Shaping the period as its own run lost that pair, the cause of the
        // 4 px EventImages width misses on One Pace's `Pirate Buggy "the Clown"` sign.
        let mut off = event_with_info("T.", "");
        let off = one(&mut off, 1500);
        let mut on = event_with_info("T.", "Kerning: yes");
        let on = one(&mut on, 1500);
        assert_eq!((off.glyphs.len(), on.glyphs.len()), (2, 2));
        let gap = |layout: &EventLayout| layout.glyphs[1].x - layout.glyphs[0].x;
        assert!(
            gap(&on) < gap(&off) - 0.1,
            "kerning off {} should be wider than on {}",
            gap(&off),
            gap(&on)
        );
        assert!(
            on.rect.width < off.rect.width,
            "kerned box {:?} should be narrower than {:?}",
            on.rect,
            off.rect
        );
    }

    #[test]
    fn q_tag_overrides_the_track_wrap_style() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let text = r"{\q2}word word word word word word word word word word";
        let mut renderer = event(text, 0);
        assert_eq!(line_count(&one(&mut renderer, 1500)), 1);
        let text = r"{\q0}word word word word word word word word word word";
        let mut renderer = event(text, 2);
        assert!(line_count(&one(&mut renderer, 1500)) > 1);
    }

    #[test]
    fn an8_is_top_centred_and_positions_the_top_left_corner() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = event(r"{\an8}hello", 0);
        let layout = one(&mut renderer, 1500);
        assert!(layout.rect.y < 50, "{:?}", layout.rect);
        assert_eq!(layout.alignment, 6);

        let mut renderer = event(r"{\an7\pos(100,50)}hello", 0);
        let layout = one(&mut renderer, 1500);
        assert!((layout.rect.x - 100).abs() <= 2, "{:?}", layout.rect);
        assert!((layout.rect.y - 50).abs() <= 2, "{:?}", layout.rect);
    }

    #[test]
    fn move_interpolates_and_later_pos_is_ignored() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = event(r"{\an7\move(100,100,200,100,0,1000)\pos(300,300)}x", 0);
        let at_start = one(&mut renderer, 1000);
        let halfway = one(&mut renderer, 1500);
        assert!((at_start.rect.x - 100).abs() <= 2, "{:?}", at_start.rect);
        assert!((halfway.rect.x - 150).abs() <= 2, "{:?}", halfway.rect);
        assert!(!halfway.collides);
    }

    #[test]
    fn transform_animates_font_size_and_first_fade_wins() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let plain = {
            let mut renderer = event(r"{\an7\pos(10,10)\fs20}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        let animated = {
            let mut renderer = event(r"{\an7\pos(10,10)\fs20\t(0,1000,\fs40)}wide", 0);
            one(&mut renderer, 2000).glyphs[0].advance
        };
        assert!(animated > plain * 1.3, "{animated} vs {plain}");

        let mut renderer = event(r"{\an7\pos(10,10)\fad(1000,0)}x", 0);
        let layout = one(&mut renderer, 1500);
        let alpha = layout.glyphs[0].colors[0].alpha;
        assert!((100..=160).contains(&alpha), "{alpha}");
    }

    #[test]
    fn reset_restores_the_named_style_colour() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let text = r"{\1c&H0000FF&\rOther}x";
        let mut renderer = event(text, 0);
        let layout = one(&mut renderer, 1500);
        assert_eq!(layout.glyphs[0].colors[0].red, 255);
        assert_eq!(layout.glyphs[0].colors[0].green, 0);
        assert_eq!(layout.glyphs[0].colors[0].blue, 0);
    }

    #[test]
    fn karaoke_reports_half_filled_after_half_the_word() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = event(r"{\an7\pos(10,10)\kf100}abc", 0);
        let at_start = one(&mut renderer, 1000);
        assert!(at_start.glyphs[0].karaoke.progress < 0.01);
        let half = one(&mut renderer, 1500);
        assert!((half.glyphs[0].karaoke.progress - 0.5).abs() < 0.01);
        assert_eq!(half.glyphs[0].karaoke.kind, Some(KaraokeKind::Sweep));

        // `\k` swaps the colour instantly at the word start.
        let mut renderer = event(r"{\an7\pos(10,10)\k100}abc", 0);
        let instant = one(&mut renderer, 1000);
        assert_eq!(instant.glyphs[0].karaoke.kind, Some(KaraokeKind::Instant));
        assert_eq!(instant.glyphs[0].karaoke.progress, 1.0);
    }

    #[test]
    fn rectangle_clip_is_converted_to_output_pixels() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = event(r"{\an7\pos(10,10)\clip(10,20,100,120)}x", 0);
        let layout = one(&mut renderer, 1500);
        let clip = layout.clip.expect("clip state");
        assert_eq!(
            clip.rect,
            Some(Rect {
                x: 10,
                y: 20,
                width: 90,
                height: 100,
            })
        );
        assert!(!clip.inverse);
    }

    #[test]
    fn non_positioned_events_in_the_same_layer_are_pushed_apart() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let text = format!(
            "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,same\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,same"
        );
        let mut renderer = renderer(&text, 0);
        let frame = renderer.layout(1500);
        assert_eq!(frame.events.len(), 2);
        assert_eq!(frame.events[0].shift_y, 0);
        assert!(frame.events[1].shift_y < 0, "{:?}", frame.events[1]);
        assert!(frame.events[1].rect.y < frame.events[0].rect.y);
    }

    #[test]
    fn scale_spacing_and_rotation_tags_reach_the_glyphs() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let base = {
            let mut renderer = event(r"{\an7\pos(10,10)}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        let scaled = {
            let mut renderer = event(r"{\an7\pos(10,10)\fscx200}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        assert!((scaled - base * 2.0).abs() < 1.0, "{scaled} vs {base}");
        let spaced = {
            let mut renderer = event(r"{\an7\pos(10,10)\fsp5}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        assert!(spaced > base + 4.0, "{spaced} vs {base}");

        let mut renderer = event(r"{\an7\pos(10,10)\frz90}wide", 0);
        let rotated = one(&mut renderer, 1500);
        assert!((rotated.glyphs[0].rotate_z - 90.0).abs() < 1e-9);
        let plain = {
            let mut renderer = event(r"{\an7\pos(10,10)}wide", 0);
            one(&mut renderer, 1500)
        };
        assert_ne!(rotated.ink, plain.ink, "rotation must change the ink box");
    }

    #[test]
    fn relative_font_size_and_edge_tags_change_state() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let plain = {
            let mut renderer = event(r"{\an7\pos(10,10)}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        let bigger = {
            let mut renderer = event(r"{\an7\pos(10,10)\fs+10}wide", 0);
            one(&mut renderer, 1500).glyphs[0].advance
        };
        assert!(bigger > plain * 1.05, "{bigger} vs {plain}");

        let mut renderer = event(r"{\an7\pos(10,10)\bord4\shad2\blur3\be2\fax0.2}wide", 0);
        let layout = one(&mut renderer, 1500);
        let glyph = &layout.glyphs[0];
        assert_eq!(glyph.border, (4.0, 4.0));
        assert_eq!(glyph.shadow, (2.0, 2.0));
        assert_eq!(glyph.blur, 3.0);
        assert_eq!(glyph.bevel, 2);
        assert_eq!(glyph.shear_x, 0.2);
    }

    #[test]
    fn scaled_border_and_shadow_and_layout_res_change_the_border_scale() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let scaled = "[Script Info]\nScriptType: v4.00+\nPlayResX: 100\nPlayResY: 100\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,10,0,2,0,0,0,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,x";
        let unscaled = scaled.replace(
            "ScaledBorderAndShadow: yes",
            "ScaledBorderAndShadow: no\nLayoutResX: 200\nLayoutResY: 200",
        );
        let script = rpv_ass::parse_script(scaled);
        let mut renderer = LayoutEngine::new(&script, FontSelector::new(&[], &[]));
        renderer.set_frame_size(100, 100, 100, 100);
        let with_sbas = one(&mut renderer, 1500);
        let script = rpv_ass::parse_script(&unscaled);
        let mut renderer = LayoutEngine::new(&script, FontSelector::new(&[], &[]));
        renderer.set_frame_size(100, 100, 100, 100);
        let without = one(&mut renderer, 1500);
        assert!(
            with_sbas.rect.width > without.rect.width + 5,
            "{:?} vs {:?}",
            with_sbas.rect,
            without.rect
        );
    }

    #[test]
    fn bidi_levels_put_a_pure_arabic_line_in_one_rtl_run() {
        let style = GlyphStyle {
            family: "Arial".into(),
            font_size: 20.0,
            font_size_em: false,
            bold: 400,
            italic: 0,
            colors: [rpv_ass::Color::default(); 4],
            pre_fade: [rpv_ass::Color::default(); 4],
            fade: 0,
            flags: crate::state::Flags::default(),
            border_style: 1,
            border_x: 0.0,
            border_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            spacing: 0.0,
            be: 0,
            blur: 0.0,
            shadow_x: 0.0,
            shadow_y: 0.0,
            frx: 0.0,
            fry: 0.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            encoding: 0,
            effect_kind: EffectKind::None,
            effect_timing: 0,
            effect_skip_timing: 0,
            reset_effect: false,
        };
        let chars: Vec<StyledChar> = "مرحبا"
            .chars()
            .map(|ch| StyledChar {
                ch,
                style: style.clone(),
                starts_new_run: false,
                face: None,
                size: 20.0,
                drawing: None,
                drawing_scale: 0,
                pbo: 0.0,
            })
            .collect();
        let text_chars: Vec<char> = chars.iter().map(|c| c.ch).collect();
        let levels = crate::bidi::resolve_levels(&text_chars, false);
        assert!(levels.iter().all(|level| *level == 1), "{levels:?}");
        let latin: Vec<char> = "abc".chars().collect();
        let levels = crate::bidi::resolve_levels(&latin, false);
        assert!(levels.iter().all(|level| *level == 0), "{levels:?}");
    }

    #[test]
    fn time_index_matches_the_linear_scan() {
        let script = format!(
            "{HEADER}\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,a
Dialogue: 0,0:00:01.00,0:00:04.00,Default,,0,0,0,,b
Dialogue: 0,0:00:03.00,0:00:03.50,Default,,0,0,0,,c
Dialogue: 0,0:00:05.00,0:00:09.00,Default,,0,0,0,,d
Dialogue: 0,0:00:09.00,0:00:09.00,Default,,0,0,0,,never
"
        );
        let engine = renderer(&script, 0);
        let mut got = Vec::new();
        for time in (-200..=10_000).step_by(37) {
            let want: Vec<usize> = (0..engine.events.len())
                .filter(|&index| {
                    engine.events[index].start_ms <= time && time < engine.events[index].end_ms
                })
                .take(512)
                .collect();
            engine
                .time_index
                .visible(&engine.events, time, 512, &mut got);
            assert_eq!(got, want, "at {time} ms");
        }
    }

    #[test]
    fn scaled_border_and_shadow_no_without_layout_res_keeps_unit_border_scale() {
        let script = rpv_ass::parse_script(
            "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: no\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n",
        );
        let mut engine = LayoutEngine::new(&script, FontSelector::new(&[], &[]));
        engine.set_frame_size(1920, 1080, 1920, 1080);
        let scales = engine.scales();
        assert!((scales.screen_x - 5.0).abs() < 1e-6);
        assert!((scales.border_x - 1.0).abs() < 1e-6);
        assert!((scales.border_y - 1.0).abs() < 1e-6);
    }

    #[test]
    fn bidi_rtl_paragraph_keeps_embedded_latin_at_even_level_two_and_auto_detects() {
        let style = GlyphStyle {
            family: "Arial".into(),
            font_size: 20.0,
            font_size_em: false,
            bold: 400,
            italic: 0,
            colors: [rpv_ass::Color::default(); 4],
            pre_fade: [rpv_ass::Color::default(); 4],
            fade: 0,
            flags: crate::state::Flags::default(),
            border_style: 1,
            border_x: 0.0,
            border_y: 0.0,
            shadow_x: 0.0,
            shadow_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            spacing: 0.0,
            blur: 0.0,
            be: 0,
            frx: 0.0,
            fry: 0.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            effect_kind: EffectKind::None,
            effect_timing: 0,
            effect_skip_timing: 0,
            reset_effect: false,
            encoding: 1,
        };
        let chars: Vec<StyledChar> = "مرحبا ABC عالم"
            .chars()
            .map(|ch| StyledChar {
                ch,
                style: style.clone(),
                starts_new_run: false,
                face: None,
                size: 20.0,
                drawing: None,
                drawing_scale: 0,
                pbo: 0.0,
            })
            .collect();
        let text_chars: Vec<char> = chars.iter().map(|c| c.ch).collect();
        assert!(crate::bidi::detect_paragraph_rtl(&text_chars));
        let levels = crate::bidi::resolve_levels(&text_chars, true);
        // Arabic chars at level 1, embedded Latin "ABC" at even level 2!
        assert_eq!(levels[0], 1);
        assert_eq!(levels[6], 2);
        assert_eq!(levels[7], 2);
        assert_eq!(levels[8], 2);
        assert_eq!(*levels.last().unwrap(), 1);
    }

    #[test]
    fn cjk_wraps_without_spaces_and_collisions_reverse_keeps_newer_event_on_baseline() {
        let style = GlyphStyle {
            family: "Arial".into(),
            font_size: 20.0,
            font_size_em: false,
            bold: 400,
            italic: 0,
            colors: [rpv_ass::Color::default(); 4],
            pre_fade: [rpv_ass::Color::default(); 4],
            fade: 0,
            flags: crate::state::Flags::default(),
            border_style: 1,
            border_x: 0.0,
            border_y: 0.0,
            shadow_x: 0.0,
            shadow_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            spacing: 0.0,
            blur: 0.0,
            be: 0,
            frx: 0.0,
            fry: 0.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            effect_kind: EffectKind::None,
            effect_timing: 0,
            effect_skip_timing: 0,
            reset_effect: false,
            encoding: 1,
        };
        let chars: Vec<StyledChar> = "日本語の字幕はスペースなしで折り返す。"
            .chars()
            .map(|ch| StyledChar {
                ch,
                style: style.clone(),
                starts_new_run: false,
                face: None,
                size: 20.0,
                drawing: None,
                drawing_scale: 0,
                pbo: 0.0,
            })
            .collect();
        let indexes: Vec<usize> = (0..chars.len()).collect();
        let widths = vec![20.0; chars.len()];
        let ink = vec![(0.0, 20.0); chars.len()];
        let lines = wrap_line(&chars, &indexes, &widths, &ink, 120.0, 0);
        assert!(lines.len() >= 3, "CJK without spaces must wrap: {lines:?}");
        // Kinsoku: closing period '。' must not start a line on its own.
        assert!(
            lines
                .iter()
                .all(|&(start, _)| chars[indexes[start]].ch != '。'),
            "{lines:?}"
        );
        // Collisions: Reverse keeps event 1 at the bottom and shifts event 0 up, updating center_y.
        if has_arial() {
            let script = format!(
                "{HEADER}\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,first\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,second\n"
            )
            .replace("PlayResY: 288", "PlayResY: 288\nCollisions: Reverse");
            let mut engine = renderer(&script, 0);
            let frame = engine.layout(1500);
            assert_eq!(frame.events.len(), 2);
            assert!(
                frame.events[0].shift_y < 0 && frame.events[1].shift_y == 0,
                "Collisions: Reverse must shift the older line up: {:?}",
                frame
                    .events
                    .iter()
                    .map(|e| (e.read_order, e.shift_y))
                    .collect::<Vec<_>>()
            );
            assert!(
                (frame.events[0].glyphs[0].center_y
                    - frame.events[1].glyphs[0].center_y
                    - f64::from(frame.events[0].shift_y))
                .abs()
                    < 1.0
            );
        }
    }

    #[test]
    fn move_preserves_explicit_origin_while_default_center_moves() {
        if !has_arial() {
            return;
        }
        let mut with_org = event(r"{\move(20,20,120,80,0,1000)\org(50,50)\frz15}hi", 0);
        let a = one(&mut with_org, 1000);
        let b = one(&mut with_org, 1500);
        assert!(b.has_origin);
        assert!(
            (a.glyphs[0].center_x - b.glyphs[0].center_x).abs() < 1e-6
                && (a.glyphs[0].center_y - b.glyphs[0].center_y).abs() < 1e-6,
            "explicit \\org must not translate during \\move"
        );
    }

    #[test]
    fn bidi_mixed_layout_orders_runs_and_keeps_arabic_joining_across_tags() {
        let fonts = FontSelector::new(&[], &[]);
        // Verify mixed Hebrew + Latin + numbers + brackets visual order via place_line & layout.
        let text = "שלום (world) 12:30 כאן";
        let style = GlyphStyle {
            family: "Arial".into(),
            font_size: 20.0,
            font_size_em: false,
            bold: 400,
            italic: 0,
            colors: [rpv_ass::Color::default(); 4],
            pre_fade: [rpv_ass::Color::default(); 4],
            fade: 0,
            flags: crate::state::Flags::default(),
            border_style: 1,
            border_x: 0.0,
            border_y: 0.0,
            shadow_x: 0.0,
            shadow_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            spacing: 0.0,
            blur: 0.0,
            be: 0,
            frx: 0.0,
            fry: 0.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            effect_kind: EffectKind::None,
            effect_timing: 0,
            effect_skip_timing: 0,
            reset_effect: false,
            encoding: 1,
        };
        let chars_vec: Vec<char> = text.chars().collect();
        assert!(crate::bidi::detect_paragraph_rtl(&chars_vec));
        let lvls = crate::bidi::resolve_levels(&chars_vec, true);
        // "שלום" (0..4)=1, " (" (4..6)=1, "world" (6..11)=2, ") " (11..13)=1, "12:30" (13..18)=2, " כאן" (18..22)=1.
        assert!(lvls[0..6].iter().all(|&l| l == 1), "{lvls:?}");
        assert!(lvls[6..11].iter().all(|&l| l == 2), "{lvls:?}");
        assert!(lvls[11..13].iter().all(|&l| l == 1), "{lvls:?}");
        assert!(lvls[13..18].iter().all(|&l| l == 2), "{lvls:?}");
        assert!(lvls[18..22].iter().all(|&l| l == 1), "{lvls:?}");

        // L1 trailing tab/whitespace resets to paragraph base level in place_line.
        let line_text = "שלום abc\t ";
        let face = fonts
            .select("Arial", 400, false, 'a')
            .or_else(|| fonts.select("DejaVu Sans", 400, false, 'a'));
        if let Some(face) = face {
            let mut fm = FontManager::new(fonts.clone());
            let styled: Vec<StyledChar> = line_text
                .chars()
                .map(|ch| StyledChar {
                    ch,
                    style: style.clone(),
                    starts_new_run: false,
                    face: fonts
                        .select("DejaVu Sans", 400, false, ch)
                        .or_else(|| Some(face.clone())),
                    size: 20.0,
                    drawing: None,
                    drawing_scale: 0,
                    pbo: 0.0,
                })
                .collect();
            let indexes: Vec<usize> = (0..styled.len()).collect();
            let shape = shape_line(&mut fm, &styled, &indexes, true, 1.0, false);
            let placed = place_line(&shape, &styled, &indexes, true);
            assert!(!placed.glyphs.is_empty());
            // The trailing tab (index 8) must sit at the visual left edge (x <= first RTL/LTR glyph x)
            // because L1 resets trailing S/WS to RTL base level 1.
            let tab_glyph = placed.glyphs.iter().find(|g| g.char_index == 8);
            let heb_glyph = placed.glyphs.iter().find(|g| g.char_index == 0);
            if let (Some(tab), Some(heb)) = (tab_glyph, heb_glyph) {
                assert!(
                    tab.x <= heb.x,
                    "trailing tab should reset to RTL left end: tab.x={} heb.x={}",
                    tab.x,
                    heb.x
                );
            }
        }

        // Arabic contextual joining across an inline color tag keeps a single HarfRust shaping run
        // while build_event still assigns distinct GlyphLayout::run IDs for each color.
        if let Some(ar_face) = fonts
            .select("DejaVu Sans", 400, false, 'م')
            .or_else(|| fonts.select("Noto Sans Arabic", 400, false, 'م'))
            .or_else(|| fonts.select("FreeSans", 400, false, 'م'))
        {
            let mut fm = FontManager::new(fonts.clone());
            let word = "مرحبا";
            let styled: Vec<StyledChar> = word
                .chars()
                .enumerate()
                .map(|(idx, ch)| {
                    let mut st = style.clone();
                    if idx >= 2 {
                        st.colors[0].red = 255;
                    }
                    StyledChar {
                        ch,
                        style: st,
                        starts_new_run: idx == 2,
                        face: Some(ar_face.clone()),
                        size: 24.0,
                        drawing: None,
                        drawing_scale: 0,
                        pbo: 0.0,
                    }
                })
                .collect();
            let indexes: Vec<usize> = (0..styled.len()).collect();
            let shape = shape_line(&mut fm, &styled, &indexes, true, 1.0, false);
            assert_eq!(
                shape.runs.len(),
                1,
                "Arabic word split by inline tag must stay in one shaping run for contextual joining"
            );
            let script = format!(
                "{HEADER}Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,مر{{\\c&H0000FF&}}حبا\n"
            );
            let mut engine = renderer(&script, 0);
            let frame = engine.layout(500);
            assert_eq!(frame.events.len(), 1);
            let unique_runs: std::collections::HashSet<u32> =
                frame.events[0].glyphs.iter().map(|g| g.run).collect();
            assert!(
                unique_runs.len() >= 2,
                "color-split Arabic glyphs must still produce separate paint runs: {unique_runs:?}"
            );
        }
    }
}
