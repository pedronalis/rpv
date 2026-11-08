//! CSS lengths stay symbolic until the CPU worker knows the video rectangle.
use rpv_ass::{FontSizeChange, Span, Tag};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Size {
    px: f64,
    vw: f64,
    vh: f64,
    vmin: f64,
    vmax: f64,
}
#[derive(Clone, Copy)]
pub(super) enum Specified {
    Length(Size),
    Relative(f64),
}
impl Specified {
    pub(super) fn parse(value: &str) -> Option<Self> {
        // CSS Fonts 4 permits a UA-defined absolute table and a simple ratio
        // for relative keywords. Keep medium at our existing 16 CSS pixels;
        // use its recommended table and a uniform 1.2 ratio for relatives.
        // https://www.w3.org/TR/css-fonts-4/#font-size-prop
        let absolute = match value {
            "xx-small" => Some(16.0 * 3.0 / 5.0),
            "x-small" => Some(12.0),
            "small" => Some(16.0 * 8.0 / 9.0),
            "medium" => Some(16.0),
            "large" => Some(16.0 * 6.0 / 5.0),
            "x-large" => Some(24.0),
            "xx-large" => Some(32.0),
            "xxx-large" => Some(48.0),
            "larger" => return Some(Self::Relative(1.2)),
            "smaller" => return Some(Self::Relative(1.0 / 1.2)),
            _ => None,
        };
        if let Some(pixels) = absolute {
            return Some(Self::Length(Size::pixels(pixels)));
        }
        if super::color::css_number(value) == Some(0.0) {
            return Some(Self::Length(Size::default()));
        }
        for (unit, factor) in [
            // vmin must precede in, whose suffix would otherwise match it.
            ("vmin", 1.0),
            ("vmax", 1.0),
            ("rem", 16.0),
            ("px", 1.0),
            ("pt", 96.0 / 72.0),
            ("pc", 16.0),
            ("in", 96.0),
            ("cm", 96.0 / 2.54),
            ("mm", 96.0 / 25.4),
            ("q", 96.0 / 101.6),
            ("vw", 1.0),
            ("vh", 1.0),
            ("em", 1.0),
            ("%", 0.01),
        ] {
            if let Some(number) = value.strip_suffix(unit) {
                let value = super::color::css_number(number)?;
                if value < 0.0 {
                    return None;
                }
                // Implementation range: keep malicious nested relative sizes
                // finite. The final physical size is also bounded below.
                let value = value.min(1_000_000.0) * factor;
                return Some(match unit {
                    "em" | "%" => Self::Relative(value),
                    "vw" => Self::Length(Size {
                        vw: value,
                        ..Size::default()
                    }),
                    "vmin" => Self::Length(Size {
                        vmin: value,
                        ..Size::default()
                    }),
                    "vmax" => Self::Length(Size {
                        vmax: value,
                        ..Size::default()
                    }),
                    "vh" => Self::Length(Size {
                        vh: value,
                        ..Size::default()
                    }),
                    _ => Self::Length(Size::pixels(value)),
                });
            }
        }
        None
    }
    pub(super) fn resolve(self, parent: Size) -> Size {
        match self {
            Self::Length(value) => value,
            Self::Relative(factor) => parent.scaled(factor),
        }
    }
}
impl Size {
    pub(super) fn pixels(px: f64) -> Self {
        Self {
            px,
            ..Self::default()
        }
    }
    pub(super) fn cue_default() -> Self {
        Self {
            vh: 5.0,
            ..Self::default()
        }
    }
    pub(super) fn scaled(self, factor: f64) -> Self {
        Self {
            px: (self.px * factor).min(1_000_000.0),
            vw: (self.vw * factor).min(1_000_000.0),
            vh: (self.vh * factor).min(1_000_000.0),
            vmin: (self.vmin * factor).min(1_000_000.0),
            vmax: (self.vmax * factor).min(1_000_000.0),
        }
    }
    pub(super) fn script_pixels(self, viewport: [u32; 2]) -> f64 {
        let height = f64::from(viewport[1].max(1));
        let width = f64::from(viewport[0]);
        let pixels = (self.px
            + self.vw * width / 100.0
            + self.vh * height / 100.0
            + self.vmin * width.min(height) / 100.0
            + self.vmax * width.max(height) / 100.0)
            .min(4096.0);
        pixels * 1080.0 / height
    }
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Sizing(pub Vec<(usize, Size)>);
impl Sizing {
    pub(super) fn shifted(mut self, offset: usize) -> Self {
        for (index, _) in &mut self.0 {
            *index += offset;
        }
        self
    }
    pub(super) fn changes_at(&self, viewport: [u32; 2]) -> bool {
        self.0
            .iter()
            .any(|(_, size)| size.script_pixels(viewport) != size.script_pixels([1920, 1080]))
    }
    pub(super) fn apply(&self, spans: &mut [Span], viewport: [u32; 2]) {
        for &(index, size) in &self.0 {
            if let Some(Span::Tags(tags)) = spans.get_mut(index)
                && let Some(Tag::FontSize(value)) =
                    tags.iter_mut().find(|t| matches!(t, Tag::FontSize(_)))
            {
                *value = FontSizeChange::Em(size.script_pixels(viewport).max(f64::MIN_POSITIVE));
            }
        }
    }
}
