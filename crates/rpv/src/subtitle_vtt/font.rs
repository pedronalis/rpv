//! Static WebVTT font properties. Temporal selectors cannot change geometry.
use super::size::{Size, Specified as SpecifiedSize};
use rpv_ass::{FontSizeChange, Tag};

#[derive(Clone, Copy)]
enum Specified<T> {
    Value(T),
    Inherit,
    Initial,
}
#[derive(Clone, Copy)]
enum Weight {
    Number(i32),
    Bolder,
    Lighter,
}
#[derive(Clone, Copy)]
pub(super) struct Declaration(Value);
#[derive(Clone, Copy)]
enum Value {
    Italic(Specified<bool>),
    Weight(Specified<Weight>),
    Size(Specified<SpecifiedSize>),
}
impl Declaration {
    pub(super) fn parse(property: &str, value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        fn specified<T>(
            value: &str,
            parse: impl FnOnce(&str) -> Option<T>,
        ) -> Option<Specified<T>> {
            match value {
                "inherit" | "unset" => Some(Specified::Inherit),
                "initial" => Some(Specified::Initial),
                _ => parse(value).map(Specified::Value),
            }
        }
        Some(Self(if property.eq_ignore_ascii_case("font-style") {
            Value::Italic(specified(&value, |s| match s {
                "normal" => Some(false),
                "italic" => Some(true),
                _ => None,
            })?)
        } else if property.eq_ignore_ascii_case("font-weight") {
            Value::Weight(specified(&value, |s| match s {
                "normal" => Some(Weight::Number(400)),
                "bold" => Some(Weight::Number(700)),
                "bolder" => Some(Weight::Bolder),
                "lighter" => Some(Weight::Lighter),
                // ASS can express static integer weights >= 100. Keep the
                // remaining CSS Fonts 4 range/variable fonts unsupported here.
                _ => super::color::css_number(s)
                    .filter(|n| (100.0..=1000.0).contains(n) && n.fract() == 0.0)
                    .map(|n| Weight::Number(n as i32)),
            })?)
        } else if property.eq_ignore_ascii_case("font-size") {
            Value::Size(specified(&value, SpecifiedSize::parse)?)
        } else {
            return None;
        }))
    }

    pub(super) fn key(self) -> u8 {
        match self.0 {
            Value::Italic(_) => 1,
            Value::Weight(_) => 2,
            Value::Size(_) => 3,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Font {
    italic: bool,
    weight: i32,
    pub(super) size: Size,
}
impl Default for Font {
    fn default() -> Self {
        Self {
            italic: false,
            weight: 400,
            size: Size::pixels(16.0),
        }
    }
}
impl Font {
    pub(super) fn element(mut self, tag: &str) -> Self {
        if tag == "i" {
            self.italic = true;
        } else if tag == "b" {
            self.weight = 700;
        } else if tag == "rt" {
            self.size = self.size.scaled(0.5);
        } else if tag.is_empty() {
            self.size = Size::cue_default();
        }
        self
    }

    pub(super) fn apply(&mut self, declaration: Declaration, parent: Self) {
        match declaration.0 {
            Value::Italic(value) => {
                self.italic = match value {
                    Specified::Value(value) => value,
                    Specified::Inherit => parent.italic,
                    Specified::Initial => false,
                }
            }
            Value::Weight(value) => {
                self.weight = match value {
                    Specified::Inherit => parent.weight,
                    Specified::Initial => 400,
                    Specified::Value(Weight::Number(value)) => value,
                    // CSS Fonts 4 §2.2.1, resolved from the computed parent, not
                    // from the face selected by the rasterizer or this node's UA style.
                    Specified::Value(Weight::Bolder) => match parent.weight {
                        w if w < 350 => 400,
                        w if w < 550 => 700,
                        w if w < 900 => 900,
                        w => w,
                    },
                    Specified::Value(Weight::Lighter) => match parent.weight {
                        w if w < 550 => 100,
                        w if w < 750 => 400,
                        _ => 700,
                    },
                }
            }
            Value::Size(value) => {
                self.size = match value {
                    Specified::Inherit => parent.size,
                    Specified::Initial => Size::pixels(16.0),
                    Specified::Value(value) => value.resolve(parent.size),
                };
            }
        }
    }

    pub(super) fn tags(self) -> Vec<Tag> {
        let size = self.size.script_pixels([1920, 1080]);
        vec![
            Tag::Italic(Some(self.italic)),
            Tag::Bold(Some(self.weight)),
            Tag::FontSize(FontSizeChange::Em(size.max(f64::MIN_POSITIVE))),
            Tag::ScaleX(Some(if size == 0.0 { 0.0 } else { 1.0 })),
            Tag::ScaleY(Some(if size == 0.0 { 0.0 } else { 1.0 })),
        ]
    }
}
