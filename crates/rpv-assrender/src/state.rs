//! Event-local override state, mirroring libass's `RenderContext`.
//!
//! Tags are applied in text order with the same precedence as libass: `\pos`/`\move` and `\org`
//! keep the first value, `\an`/`\a` keep the first alignment, and only the first `\fad`/`\fade`
//! wins. Every glyph snapshots the state after the tags that precede it, which is why colours,
//! border and karaoke markers can change in the middle of a line.

use rpv_ass::{
    Alignment, AlphaTarget, Axis, Color, ColorTarget, Fade, FontSizeChange, KaraokeKind,
    RotationAxis, Tag,
};
use std::sync::Arc;

pub(crate) const FADE_DEFAULT: i32 = 0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClipState {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub inverse: bool,
    /// A `\clip(m ...)` was seen; `commands` is owned by the state that parsed it.
    pub drawing: Option<DrawingClip>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DrawingClip {
    pub scale: u32,
    pub commands: String,
    pub inverse: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    pub underline: bool,
    pub strikeout: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectKind {
    None,
    Karaoke,
    KaraokeFill,
    KaraokeOutline,
}

/// A resolved ASS style, with its alignment already in libass's internal encoding.
#[derive(Clone, Debug)]
pub(crate) struct StyleData {
    pub name: String,
    pub font_name: Arc<str>,
    pub font_size: f64,
    pub colors: [Color; 4],
    pub bold: i32,
    pub italic: i32,
    pub flags: Flags,
    pub scale_x: f64,
    pub scale_y: f64,
    pub spacing: f64,
    pub angle: f64,
    pub border_style: i32,
    pub outline: f64,
    pub shadow: f64,
    pub blur: f64,
    pub alignment: i32,
    pub margin_l: i32,
    pub margin_r: i32,
    pub margin_v: i32,
    pub encoding: i32,
}

impl StyleData {
    pub fn from_ass(style: &rpv_ass::Style, format: rpv_ass::ScriptFormat) -> Self {
        let alignment = match format {
            rpv_ass::ScriptFormat::Ass => numpad2align(style.alignment),
            rpv_ass::ScriptFormat::Ssa => match style.alignment {
                8 => 3,
                4 => 11,
                value => value,
            },
        };
        Self {
            name: style.name.clone(),
            font_name: Arc::from(style.font_name.as_str()),
            font_size: style.font_size,
            colors: [
                style.primary_color,
                style.secondary_color,
                style.outline_color,
                style.back_color,
            ],
            bold: match style.font_weight {
                Some(w) => i32::from(w.clamp(100, 900)),
                None => {
                    if style.bold {
                        700
                    } else {
                        400
                    }
                }
            },
            italic: i32::from(style.italic),
            flags: Flags {
                underline: style.underline,
                strikeout: style.strikeout,
            },
            scale_x: style.scale_x,
            scale_y: style.scale_y,
            spacing: style.spacing,
            angle: style.angle,
            border_style: style.border_style,
            outline: style.outline,
            shadow: style.shadow,
            blur: style.blur,
            alignment,
            margin_l: style.margin_l,
            margin_r: style.margin_r,
            margin_v: style.margin_v,
            encoding: style.encoding,
        }
    }
}

/// libass's built-in fallback style, used when an event names no existing style.
pub(crate) fn default_style() -> StyleData {
    StyleData {
        name: "Default".into(),
        font_name: Arc::from("Arial"),
        font_size: 18.0,
        colors: [
            Color {
                alpha: 0,
                red: 255,
                green: 255,
                blue: 255,
            },
            Color {
                alpha: 0,
                red: 255,
                green: 255,
                blue: 0,
            },
            Color::default(),
            Color {
                alpha: 128,
                ..Color::default()
            },
        ],
        bold: 200,
        italic: 0,
        flags: Flags::default(),
        scale_x: 1.0,
        scale_y: 1.0,
        spacing: 0.0,
        angle: 0.0,
        border_style: 1,
        outline: 2.0,
        shadow: 3.0,
        blur: 0.0,
        alignment: 2,
        margin_l: 20,
        margin_r: 20,
        margin_v: 20,
        encoding: 0,
    }
}

/// libass `numpad2align`.
pub(crate) fn numpad2align(value: i32) -> i32 {
    let value = if value < 0 {
        value.saturating_neg()
    } else {
        value
    };
    let mut result = ((value - 1).rem_euclid(3)) + 1;
    match value {
        1..=3 => result |= 0, // VALIGN_SUB
        4..=6 => result |= 8, // VALIGN_CENTER
        _ => result |= 4,     // VALIGN_TOP
    }
    result
}

/// Fields that change while the event text is parsed but are not part of a glyph snapshot.
#[derive(Clone, Debug)]
pub(crate) struct RenderState {
    pub style: Arc<StyleData>,
    pub colors: [Color; 4],
    pub pre_fade: [Color; 4],
    pub family: Arc<str>,
    pub font_size: f64,
    pub font_size_em: bool,
    pub bold: i32,
    pub italic: i32,
    pub flags: Flags,
    pub border_style: i32,
    pub border_x: f64,
    pub border_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub spacing: f64,
    pub be: u8,
    pub blur: f64,
    pub shadow_x: f64,
    pub shadow_y: f64,
    pub frx: f64,
    pub fry: f64,
    pub frz: f64,
    pub fax: f64,
    pub fay: f64,
    pub pbo: f64,
    pub encoding: i32,
    pub wrap_style: u8,
    pub alignment: i32,
    pub pos: Option<(f64, f64)>,
    pub origin: Option<(f64, f64)>,
    pub clip: ClipState,
    pub clip_active: bool,
    pub fade: i32,
    pub parsed_alignment: bool,
    pub parsed_fade: bool,
    pub effect_kind: EffectKind,
    pub effect_timing: i32,
    pub effect_skip_timing: i32,
    pub reset_effect: bool,
    pub drawing_scale: u32,
    pub detect_collisions: bool,
    pub event_start_ms: i64,
    pub event_duration_ms: i64,
    pub now_ms: i64,
}

impl RenderState {
    pub fn new(
        style: Arc<StyleData>,
        wrap_style: u8,
        event_start_ms: i64,
        event_duration_ms: i64,
        now_ms: i64,
        play_res: (u32, u32),
    ) -> Self {
        let mut state = Self {
            style: style.clone(),
            colors: style.colors,
            pre_fade: style.colors,
            family: Arc::clone(&style.font_name),
            font_size: style.font_size,
            font_size_em: false,
            bold: style.bold,
            italic: style.italic,
            flags: style.flags,
            border_style: style.border_style,
            border_x: style.outline,
            border_y: style.outline,
            scale_x: style.scale_x,
            scale_y: style.scale_y,
            spacing: style.spacing,
            be: 0,
            blur: style.blur,
            shadow_x: style.shadow,
            shadow_y: style.shadow,
            frx: 0.0,
            fry: 0.0,
            frz: style.angle,
            fax: 0.0,
            fay: 0.0,
            pbo: 0.0,
            encoding: style.encoding,
            wrap_style,
            alignment: style.alignment,
            pos: None,
            origin: None,
            clip: ClipState {
                x0: 0,
                y0: 0,
                x1: play_res.0 as i32,
                y1: play_res.1 as i32,
                inverse: false,
                drawing: None,
            },
            clip_active: false,
            fade: FADE_DEFAULT,
            parsed_alignment: false,
            parsed_fade: false,
            effect_kind: EffectKind::None,
            effect_timing: 0,
            effect_skip_timing: 0,
            reset_effect: false,
            drawing_scale: 0,
            detect_collisions: true,
            event_start_ms,
            event_duration_ms,
            now_ms,
        };
        state.refresh_pre_fade();
        state
    }

    /// Snapshot of everything a glyph keeps. Fade is applied to the colours the way libass does
    /// when the character is emitted.
    pub fn snapshot(&self) -> GlyphStyle {
        let mut colors = self.colors;
        for color in &mut colors {
            if self.fade > 0 {
                color.alpha = mult_alpha(color.alpha, self.fade as u8);
            }
        }
        GlyphStyle {
            family: Arc::clone(&self.family),
            font_size: self.font_size,
            font_size_em: self.font_size_em,
            bold: self.bold,
            italic: self.italic,
            colors,
            fade: self.fade,
            pre_fade: self.pre_fade,
            flags: self.flags,
            border_style: self.border_style,
            border_x: self.border_x,
            border_y: self.border_y,
            scale_x: self.scale_x,
            scale_y: self.scale_y,
            spacing: self.spacing,
            be: self.be,
            blur: self.blur,
            shadow_x: self.shadow_x,
            shadow_y: self.shadow_y,
            frx: self.frx,
            fry: self.fry,
            frz: self.frz,
            fax: self.fax,
            fay: self.fay,
            encoding: self.encoding,
            effect_kind: self.effect_kind,
            effect_timing: self.effect_timing,
            effect_skip_timing: self.effect_skip_timing,
            reset_effect: self.reset_effect,
        }
    }

    fn refresh_pre_fade(&mut self) {
        self.pre_fade = self.colors;
    }

    /// Applies `\r` and the style reset libass performs at the start of an event.
    pub fn reset_to_style(&mut self, style: Option<Arc<StyleData>>) {
        let style = style.unwrap_or_else(|| self.style.clone());
        self.style = style.clone();
        self.colors = style.colors;
        self.refresh_pre_fade();
        self.family = Arc::clone(&style.font_name);
        self.font_size = style.font_size;
        self.font_size_em = false;
        self.bold = style.bold;
        self.italic = style.italic;
        self.flags = style.flags;
        self.border_style = style.border_style;
        self.border_x = style.outline;
        self.border_y = style.outline;
        self.scale_x = style.scale_x;
        self.scale_y = style.scale_y;
        self.spacing = style.spacing;
        self.be = 0;
        self.blur = style.blur;
        self.shadow_x = style.shadow;
        self.shadow_y = style.shadow;
        self.frx = 0.0;
        self.fry = 0.0;
        self.frz = style.angle;
        self.fax = 0.0;
        self.fay = 0.0;
        self.encoding = style.encoding;
    }

    pub fn apply_tags(
        &mut self,
        tags: &[Tag],
        power: f64,
        styles: &[Arc<StyleData>],
        style_of_event: &Arc<StyleData>,
    ) {
        for tag in tags {
            self.apply_tag(tag, power, styles, style_of_event);
        }
    }

    fn apply_tag(
        &mut self,
        tag: &Tag,
        power: f64,
        styles: &[Arc<StyleData>],
        style_of_event: &Arc<StyleData>,
    ) {
        let pwr = power;
        match tag {
            Tag::Border { axis, width } => {
                let (mut x, mut y) = (self.border_x, self.border_y);
                match (axis, width) {
                    (Axis::X, Some(value)) => x = lerp(self.border_x, *value, pwr).max(0.0),
                    (Axis::Y, Some(value)) => y = lerp(self.border_y, *value, pwr).max(0.0),
                    (Axis::Both, Some(value)) => {
                        x = lerp(self.border_x, *value, pwr).max(0.0);
                        y = lerp(self.border_y, *value, pwr).max(0.0);
                    }
                    (Axis::X, None) => x = self.style.outline,
                    (Axis::Y, None) => y = self.style.outline,
                    (Axis::Both, None) => {
                        x = self.style.outline;
                        y = self.style.outline;
                    }
                }
                self.border_x = x;
                self.border_y = y;
            }
            Tag::Shadow { axis, offset } => {
                let style = self.style.shadow;
                match (axis, offset) {
                    (Axis::X, Some(value)) => {
                        self.shadow_x = lerp(self.shadow_x, *value, pwr);
                    }
                    (Axis::Y, Some(value)) => {
                        self.shadow_y = lerp(self.shadow_y, *value, pwr);
                    }
                    (Axis::Both, Some(value)) => {
                        self.shadow_x = lerp(self.shadow_x, *value, pwr).max(0.0);
                        self.shadow_y = lerp(self.shadow_y, *value, pwr).max(0.0);
                    }
                    (Axis::X, None) => self.shadow_x = style,
                    (Axis::Y, None) => self.shadow_y = style,
                    (Axis::Both, None) => {
                        self.shadow_x = style;
                        self.shadow_y = style;
                    }
                }
            }
            Tag::ShearX(value) => self.fax = lerp(self.fax, *value, pwr),
            Tag::ShearY(value) => self.fay = lerp(self.fay, *value, pwr),
            Tag::Blur(value) => {
                self.blur = lerp(self.blur, value.clamp(0.0, 100.0), pwr).clamp(0.0, 100.0);
            }
            Tag::ScaleX(value) => {
                self.scale_x = match value {
                    Some(value) => lerp(self.scale_x, *value, pwr).max(0.0),
                    None => self.style.scale_x,
                };
            }
            Tag::ScaleY(value) => {
                self.scale_y = match value {
                    Some(value) => lerp(self.scale_y, *value, pwr).max(0.0),
                    None => self.style.scale_y,
                };
            }
            Tag::ResetScale => {
                self.scale_x = self.style.scale_x;
                self.scale_y = self.style.scale_y;
            }
            Tag::FontSpacing(value) => {
                self.spacing = match value {
                    Some(value) => lerp(self.spacing, *value, pwr),
                    None => self.style.spacing,
                };
            }
            Tag::FontSize(change) => {
                self.font_size_em = match change {
                    FontSizeChange::Em(_) => true,
                    FontSizeChange::Set(_) | FontSizeChange::Style => false,
                    FontSizeChange::Scale(_) => self.font_size_em,
                };
                let value = match change {
                    FontSizeChange::Set(value) | FontSizeChange::Em(value) => {
                        lerp(self.font_size, *value, pwr)
                    }
                    FontSizeChange::Scale(tenths) => self.font_size * (1.0 + pwr * tenths / 10.0),
                    FontSizeChange::Style => self.style.font_size,
                };
                self.font_size = if value <= 0.0 {
                    self.style.font_size
                } else {
                    value
                };
            }
            Tag::Rotation { axis, degrees } => {
                let current = match axis {
                    RotationAxis::X => self.frx,
                    RotationAxis::Y => self.fry,
                    RotationAxis::Z => self.frz,
                };
                let value = match degrees {
                    Some(value) => lerp(current, *value, pwr),
                    None => match axis {
                        RotationAxis::Z => self.style.angle,
                        RotationAxis::X | RotationAxis::Y => 0.0,
                    },
                };
                set_rotation(self, *axis, value);
            }
            Tag::FontName(name) => {
                self.family = match name.as_deref() {
                    Some(name) => Arc::from(name),
                    None => Arc::clone(&self.style.font_name),
                };
            }
            Tag::Alpha { target, alpha } => {
                if *target == AlphaTarget::All {
                    for index in 0..4 {
                        if let Some(alpha) = alpha {
                            change_alpha(&mut self.colors[index], *alpha, pwr);
                            self.pre_fade[index].alpha = self.colors[index].alpha;
                        } else {
                            self.colors[index].alpha = self.style.colors[index].alpha;
                            self.pre_fade[index].alpha = self.style.colors[index].alpha;
                        }
                    }
                } else {
                    let index = alpha_slot(*target);
                    if let Some(alpha) = alpha {
                        change_alpha(&mut self.colors[index], *alpha, pwr);
                        self.pre_fade[index].alpha = self.colors[index].alpha;
                    } else {
                        self.colors[index].alpha = self.style.colors[index].alpha;
                        self.pre_fade[index].alpha = self.style.colors[index].alpha;
                    }
                }
            }
            Tag::Color { target, color } => {
                let index = color_index(*target);
                match color {
                    Some(color) => {
                        change_color(&mut self.colors[index], *color, pwr);
                        self.pre_fade[index] = self.colors[index];
                    }
                    None => {
                        self.colors[index] = self.style.colors[index];
                        self.pre_fade[index] = self.colors[index];
                    }
                }
            }
            Tag::Alignment(alignment) => {
                if !self.parsed_alignment {
                    self.alignment = match alignment {
                        Some(Alignment::Numpad(value)) => numpad2align(i32::from(*value)),
                        Some(Alignment::Legacy(value)) => {
                            if (1..=11).contains(value) {
                                if value & 3 == 0 { 5 } else { i32::from(*value) }
                            } else {
                                self.style.alignment
                            }
                        }
                        None => self.style.alignment,
                    };
                    self.parsed_alignment = true;
                }
            }
            Tag::Position { x, y } => {
                if self.pos.is_none() {
                    self.pos = Some((*x, *y));
                    self.detect_collisions = false;
                }
            }
            Tag::Move {
                x1,
                y1,
                x2,
                y2,
                t1,
                t2,
            } => {
                if self.pos.is_some() {
                    return;
                }
                let (mut t1, mut t2) = match (t1, t2) {
                    (Some(t1), Some(t2)) => (*t1, *t2),
                    _ => (0, 0),
                };
                if t1 <= 0 && t2 <= 0 {
                    t1 = 0;
                    t2 = self.event_duration_ms as i32;
                }
                let delta = (t2 as u32).wrapping_sub(t1 as u32);
                let t = (self.now_ms - self.event_start_ms) as i32;
                let k = if t <= t1 {
                    0.0
                } else if t >= t2 {
                    1.0
                } else {
                    ((t as u32).wrapping_sub(t1 as u32)) as f64 / delta as f64
                };
                self.pos = Some((k * (x2 - x1) + x1, k * (y2 - y1) + y1));
                self.detect_collisions = false;
            }
            Tag::Origin { x, y } => {
                if self.origin.is_none() {
                    self.origin = Some((*x, *y));
                    self.detect_collisions = false;
                }
            }
            Tag::FadeSimple { in_ms, out_ms } => {
                if !self.parsed_fade {
                    let t2 = *in_ms;
                    let t3 = *out_ms;
                    let t4 = self.event_duration_ms as i32;
                    self.fade = interpolate_alpha(
                        self.now_ms - self.event_start_ms,
                        0,
                        t2,
                        (t4 as u32).wrapping_sub(t3 as u32) as i32,
                        t4,
                        0xff,
                        0,
                        0xff,
                    );
                    self.parsed_fade = true;
                    self.refresh_pre_fade();
                }
            }
            Tag::Fade(fade) => self.apply_fade(fade),
            Tag::Transform(transform) => {
                // libass disables collision for every \t, even when it carries no tags.
                self.detect_collisions = false;
                let t = self.now_ms - self.event_start_ms;
                let t1 = transform.start_ms;
                let mut t2 = transform.end_ms;
                if t2 == 0 {
                    t2 = self.event_duration_ms as i32;
                }
                let delta = (t2 as u32).wrapping_sub(t1 as u32);
                let k = if t < i64::from(t1) {
                    0.0
                } else if t >= i64::from(t2) {
                    1.0
                } else {
                    (((t as u32).wrapping_sub(t1 as u32)) as f64 / delta as f64)
                        .powf(transform.accel)
                };
                self.apply_tags(&transform.tags, k, styles, style_of_event);
            }
            Tag::Clip { inverse, shape } => self.apply_clip(*inverse, shape, pwr),
            Tag::DrawingScale(scale) => self.drawing_scale = *scale,
            Tag::BaselineOffset(offset) => self.pbo = *offset,
            Tag::Reset(name) => {
                let target = name
                    .as_deref()
                    .and_then(|name| find_style_index(styles, name))
                    .map(|idx| styles[idx].clone());
                self.reset_to_style(target.or_else(|| Some(style_of_event.clone())));
            }
            Tag::Bold(value) => {
                self.bold = match value {
                    Some(value) if *value == 0 || *value == 1 || *value >= 100 => *value,
                    _ => self.style.bold,
                };
            }
            Tag::Italic(value) => {
                self.italic = match value {
                    Some(value) => i32::from(*value),
                    None => self.style.italic,
                };
            }
            Tag::Underline(value) => {
                self.flags.underline = value.unwrap_or(self.style.flags.underline);
            }
            Tag::Strikeout(value) => {
                self.flags.strikeout = value.unwrap_or(self.style.flags.strikeout);
            }
            Tag::Bevel(value) => {
                let interpolated = lerp(f64::from(self.be), f64::from(*value), pwr) + 0.5;
                self.be = interpolated.trunc().clamp(0.0, 127.0) as u8;
            }
            Tag::FontEncoding(value) => {
                self.encoding = value.unwrap_or(self.style.encoding);
            }
            Tag::WrapStyle(value) => {
                self.wrap_style = value.unwrap_or(self.wrap_style);
            }
            Tag::Karaoke { kind, duration_cs } => {
                self.effect_skip_timing = self.effect_skip_timing.wrapping_add(self.effect_timing);
                self.effect_timing = (*duration_cs * 10.0).trunc() as i32;
                self.effect_kind = match kind {
                    KaraokeKind::Instant => EffectKind::Karaoke,
                    KaraokeKind::Sweep => EffectKind::KaraokeFill,
                    KaraokeKind::Outline => EffectKind::KaraokeOutline,
                };
            }
            Tag::KaraokeTiming { offset_cs } => {
                self.effect_skip_timing = (*offset_cs * 10.0).trunc() as i32;
                self.effect_timing = 0;
                self.reset_effect = true;
            }
        }
    }

    fn apply_fade(&mut self, fade: &Fade) {
        if self.parsed_fade {
            return;
        }
        let [t1, t2, t3, t4] = fade.times;
        // A two-time form is not representable in `Fade`; the parser emits `FadeSimple` there.
        let duration = self.event_duration_ms as i32;
        let (t1, t2, t3, t4) = if t1 == -1 && t4 == -1 {
            (
                0,
                t2,
                (duration as u32).wrapping_sub(t3 as u32) as i32,
                duration,
            )
        } else {
            (t1, t2, t3, t4)
        };
        self.fade = interpolate_alpha(
            self.now_ms - self.event_start_ms,
            t1,
            t2,
            t3,
            t4,
            fade.start_alpha,
            fade.mid_alpha,
            fade.end_alpha,
        );
        self.parsed_fade = true;
        self.refresh_pre_fade();
    }

    fn apply_clip(&mut self, inverse: bool, shape: &rpv_ass::ClipShape, pwr: f64) {
        self.clip_active = true;
        match shape {
            rpv_ass::ClipShape::Rectangle { x0, y0, x1, y1 } => {
                self.clip.x0 = lerp(f64::from(self.clip.x0), f64::from(*x0), pwr).trunc() as i32;
                self.clip.y0 = lerp(f64::from(self.clip.y0), f64::from(*y0), pwr).trunc() as i32;
                self.clip.x1 = lerp(f64::from(self.clip.x1), f64::from(*x1), pwr).trunc() as i32;
                self.clip.y1 = lerp(f64::from(self.clip.y1), f64::from(*y1), pwr).trunc() as i32;
                self.clip.inverse = inverse;
            }
            rpv_ass::ClipShape::Drawing { scale, commands } => {
                if self.clip.drawing.is_none() {
                    self.clip.drawing = Some(DrawingClip {
                        scale: *scale,
                        commands: commands.clone(),
                        inverse,
                    });
                }
            }
        }
    }
}

fn set_rotation(state: &mut RenderState, axis: RotationAxis, value: f64) {
    match axis {
        RotationAxis::X => state.frx = value,
        RotationAxis::Y => state.fry = value,
        RotationAxis::Z => state.frz = value,
    }
}

/// libass's `lookup_style`: ignores a leading `*`, compares ASCII case-insensitively,
/// and prefers the last matching style when duplicate names exist.
pub(crate) fn find_style_index(styles: &[Arc<StyleData>], name: &str) -> Option<usize> {
    let want = name.strip_prefix('*').unwrap_or(name);
    styles.iter().rposition(|style| {
        let candidate = style.name.strip_prefix('*').unwrap_or(&style.name);
        candidate.eq_ignore_ascii_case(want)
    })
}

fn color_index(target: ColorTarget) -> usize {
    match target {
        ColorTarget::Primary => 0,
        ColorTarget::Secondary => 1,
        ColorTarget::Outline => 2,
        ColorTarget::Back => 3,
    }
}

fn alpha_slot(target: rpv_ass::AlphaTarget) -> usize {
    use rpv_ass::AlphaTarget;
    match target {
        AlphaTarget::Primary | AlphaTarget::All => 0,
        AlphaTarget::Secondary => 1,
        AlphaTarget::Outline => 2,
        AlphaTarget::Back => 3,
    }
}

fn lerp(old: f64, new: f64, pwr: f64) -> f64 {
    old * (1.0 - pwr) + new * pwr
}

/// libass `change_color`: RGB only, alpha is preserved.
fn change_color(color: &mut Color, target: Color, pwr: f64) {
    color.red = anim_byte(target.red, color.red, pwr);
    color.green = anim_byte(target.green, color.green, pwr);
    color.blue = anim_byte(target.blue, color.blue, pwr);
}

fn change_alpha(color: &mut Color, target: u8, pwr: f64) {
    color.alpha = anim_byte(target, color.alpha, pwr);
}

fn anim_byte(new: u8, old: u8, pwr: f64) -> u8 {
    let value = f64::from(new) * pwr + f64::from(old) * (1.0 - pwr);
    value.trunc().clamp(0.0, 255.0) as u8
}

/// libass `mult_alpha`: multiply two opacity values without a division rounding toward zero.
pub(crate) fn mult_alpha(a: u8, b: u8) -> u8 {
    (u64::from(a) - (u64::from(a) * u64::from(b) + 0x7F) / 0xFF + u64::from(b)) as u8
}

/// Per-character style snapshot. Two glyphs shape in the same run only if every field matches,
/// like libass's `split_style_runs`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GlyphStyle {
    pub family: Arc<str>,
    pub font_size: f64,
    pub font_size_em: bool,
    pub bold: i32,
    pub italic: i32,
    pub colors: [Color; 4],
    pub pre_fade: [Color; 4],
    /// Fade multiplier at the time this style was snapshotted (`0` means no fade).
    pub fade: i32,
    pub flags: Flags,
    pub border_style: i32,
    pub border_x: f64,
    pub border_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub spacing: f64,
    pub be: u8,
    pub blur: f64,
    pub shadow_x: f64,
    pub shadow_y: f64,
    pub frx: f64,
    pub fry: f64,
    pub frz: f64,
    pub fax: f64,
    pub fay: f64,
    pub encoding: i32,
    pub effect_kind: EffectKind,
    pub effect_timing: i32,
    pub effect_skip_timing: i32,
    pub reset_effect: bool,
}

impl GlyphStyle {
    pub fn weight(&self) -> u16 {
        match self.bold {
            1 | -1 => 700,
            value if value <= 0 => 400,
            value => value.clamp(0, i32::from(u16::MAX)) as u16,
        }
    }

    pub fn italic(&self) -> bool {
        self.italic > 0
    }

    /// libass `starts_new_run` comparison for the fields that affect shaping/rasterizing.
    pub fn starts_new_run(&self, last: &GlyphStyle) -> bool {
        self.effect_timing != 0
            || (self.effect_kind != EffectKind::None && self.effect_kind != last.effect_kind)
            || (!Arc::ptr_eq(&self.family, &last.family) && self.family != last.family)
            || self.font_size != last.font_size
            || self.font_size_em != last.font_size_em
            || self.colors != last.colors
            || self.be != last.be
            || self.blur != last.blur
            || self.shadow_x != last.shadow_x
            || self.shadow_y != last.shadow_y
            || self.frx != last.frx
            || self.fry != last.fry
            || self.frz != last.frz
            || self.fax != last.fax
            || self.fay != last.fay
            || self.scale_x != last.scale_x
            || self.scale_y != last.scale_y
            || self.border_style != last.border_style
            || self.border_x != last.border_x
            || self.border_y != last.border_y
            || self.spacing != last.spacing
            || self.italic != last.italic
            || self.bold != last.bold
            || self.flags != last.flags
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn interpolate_alpha(
    now: i64,
    t1: i32,
    t2: i32,
    t3: i32,
    t4: i32,
    a1: i32,
    a2: i32,
    a3: i32,
) -> i32 {
    let now = now as u32;
    let a1 = i64::from(a1);
    let a2 = i64::from(a2);
    let a3 = i64::from(a3);
    let value = if (now as i64) < i64::from(t1) {
        a1
    } else if (now as i64) < i64::from(t2) {
        let cf = ((now.wrapping_sub(t1 as u32)) as i32) as f64
            / ((t2 as u32).wrapping_sub(t1 as u32)) as i32 as f64;
        (a1 as f64 * (1.0 - cf) + a2 as f64 * cf) as i64
    } else if (now as i64) < i64::from(t3) {
        a2
    } else if (now as i64) < i64::from(t4) {
        let cf = ((now.wrapping_sub(t3 as u32)) as i32) as f64
            / ((t4 as u32).wrapping_sub(t3 as u32)) as i32 as f64;
        (a2 as f64 * (1.0 - cf) + a3 as f64 * cf) as i64
    } else {
        a3
    };
    value.clamp(0, 255) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Arc<StyleData> {
        Arc::new(default_style())
    }

    fn new_state() -> RenderState {
        RenderState::new(style(), 0, 0, 2000, 500, (384, 288))
    }

    #[test]
    fn numpad_alignment_matches_libass_vertical_encoding() {
        assert_eq!(numpad2align(1), 1);
        assert_eq!(numpad2align(2), 2);
        assert_eq!(numpad2align(3), 3);
        assert_eq!(numpad2align(4), 9);
        assert_eq!(numpad2align(5), 10);
        assert_eq!(numpad2align(6), 11);
        assert_eq!(numpad2align(7), 5);
        assert_eq!(numpad2align(8), 6);
        assert_eq!(numpad2align(9), 7);
    }

    #[test]
    fn first_pos_move_and_origin_win() {
        let mut state = new_state();
        let styles = vec![style()];
        state.apply_tags(
            &[Tag::Position { x: 100.0, y: 200.0 }],
            1.0,
            &styles,
            &style(),
        );
        state.apply_tags(
            &[Tag::Move {
                x1: 0.0,
                y1: 0.0,
                x2: 50.0,
                y2: 50.0,
                t1: None,
                t2: None,
            }],
            1.0,
            &styles,
            &style(),
        );
        assert_eq!(state.pos, Some((100.0, 200.0)));
        assert!(!state.detect_collisions);
    }

    #[test]
    fn first_alignment_wins_and_legacy_values_are_kept() {
        let mut state = new_state();
        let styles = vec![style()];
        state.apply_tags(
            &[Tag::Alignment(Some(Alignment::Numpad(8)))],
            1.0,
            &styles,
            &style(),
        );
        state.apply_tags(
            &[Tag::Alignment(Some(Alignment::Numpad(1)))],
            1.0,
            &styles,
            &style(),
        );
        assert_eq!(state.alignment, 6);
        let mut legacy = new_state();
        legacy.apply_tags(
            &[Tag::Alignment(Some(Alignment::Legacy(5)))],
            1.0,
            &styles,
            &style(),
        );
        assert_eq!(legacy.alignment, 5);
    }

    #[test]
    fn transform_interpolates_with_acceleration_and_first_fade_wins() {
        let mut state = new_state();
        let styles = vec![style()];
        state.now_ms = 1000;
        state.apply_tags(
            &[Tag::Transform(rpv_ass::Transform {
                start_ms: 0,
                end_ms: 2000,
                accel: 2.0,
                tags: vec![Tag::ScaleX(Some(2.0))],
            })],
            1.0,
            &styles,
            &style(),
        );
        assert!((state.scale_x - 1.25).abs() < 1e-9, "{}", state.scale_x);
        assert!(!state.detect_collisions);

        let mut fade = new_state();
        fade.apply_tags(
            &[Tag::FadeSimple {
                in_ms: 1000,
                out_ms: 1000,
            }],
            1.0,
            &styles,
            &style(),
        );
        fade.apply_tags(
            &[Tag::FadeSimple {
                in_ms: 0,
                out_ms: 0,
            }],
            1.0,
            &styles,
            &style(),
        );
        assert!(fade.fade > 0);
        assert!(fade.parsed_fade);
    }

    #[test]
    fn karaoke_accumulates_previous_duration_in_skipped_timing() {
        let mut state = new_state();
        let styles = vec![style()];
        state.apply_tags(
            &[Tag::Karaoke {
                kind: KaraokeKind::Sweep,
                duration_cs: 10.0,
            }],
            1.0,
            &styles,
            &style(),
        );
        let first = state.snapshot();
        state.apply_tags(
            &[Tag::Karaoke {
                kind: KaraokeKind::Instant,
                duration_cs: 5.0,
            }],
            1.0,
            &styles,
            &style(),
        );
        assert_eq!(first.effect_timing, 100);
        assert_eq!(state.effect_skip_timing, 100);
        assert_eq!(state.effect_timing, 50);
    }

    #[test]
    fn alpha_and_colour_tags_mix_like_libass() {
        let mut state = new_state();
        let styles = vec![style()];
        state.apply_tags(
            &[
                Tag::Color {
                    target: ColorTarget::Primary,
                    color: Some(Color {
                        alpha: 0,
                        red: 255,
                        green: 0,
                        blue: 0,
                    }),
                },
                Tag::Alpha {
                    target: rpv_ass::AlphaTarget::Primary,
                    alpha: Some(128),
                },
            ],
            1.0,
            &styles,
            &style(),
        );
        assert_eq!(state.colors[0].red, 255);
        assert_eq!(state.colors[0].alpha, 128);
        assert_eq!(state.colors[0].blue, 0);
    }

    #[test]
    fn alpha_all_in_transform_interpolates_primary_once_not_twice() {
        let mut state = new_state();
        for c in &mut state.colors {
            c.alpha = 0;
        }
        let styles = vec![style()];
        state.apply_tags(
            &[Tag::Alpha {
                target: rpv_ass::AlphaTarget::All,
                alpha: Some(200),
            }],
            0.5,
            &styles,
            &style(),
        );
        // All four channels must interpolate identically from 0 toward 200 at pwr=0.5 (100).
        for c in &state.colors {
            assert_eq!(c.alpha, 100, "{:?}", state.colors);
        }
    }

    #[test]
    fn style_lookup_is_case_insensitive_strips_star_and_prefers_last() {
        let s1 = rpv_ass::Style {
            name: "Default".into(),
            font_size: 20.0,
            ..Default::default()
        };
        let s2 = rpv_ass::Style {
            name: "*default".into(),
            font_size: 40.0,
            ..Default::default()
        };
        let styles = vec![
            Arc::new(StyleData::from_ass(&s1, rpv_ass::ScriptFormat::Ass)),
            Arc::new(StyleData::from_ass(&s2, rpv_ass::ScriptFormat::Ass)),
        ];
        assert_eq!(find_style_index(&styles, "DEFAULT"), Some(1));
        assert_eq!(find_style_index(&styles, "*Default"), Some(1));
    }
}
