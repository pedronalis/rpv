//! The interface language.

/// A language the interface speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiLang {
    #[default]
    Pt,
    En,
    Zh,
    Ja,
}

impl UiLang {
    /// `pt`, `en`, `zh` or `ja`, as `--ui-lang` and `ui-lang` write it.
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "pt" => Some(Self::Pt),
            "en" => Some(Self::En),
            "zh" => Some(Self::Zh),
            "ja" => Some(Self::Ja),
            _ => None,
        }
    }

    /// The language of a POSIX locale such as `pt_BR.UTF-8`; English for any other.
    pub fn from_locale(locale: &str) -> Self {
        let code = locale.split(['_', '.', '@', '-']).next().unwrap_or("");
        Self::parse(code).unwrap_or(Self::En)
    }

    /// The desktop's language: the first set of `LC_ALL`, `LC_MESSAGES` and `LANG`.
    pub fn from_env() -> Self {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|value| !value.is_empty())
            .map_or(Self::En, |value| Self::from_locale(&value))
    }

    /// System families for the characters the interface typeface lacks, the closest first:
    /// Japanese forms of the Han characters unless the interface speaks Chinese.
    pub fn cjk_families(self) -> [&'static str; 4] {
        match self {
            Self::Zh => [
                "Noto Serif CJK SC",
                "Noto Sans CJK SC",
                "Noto Serif CJK JP",
                "Noto Sans CJK JP",
            ],
            _ => [
                "Noto Serif CJK JP",
                "Noto Sans CJK JP",
                "Noto Serif CJK SC",
                "Noto Sans CJK SC",
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_map_to_the_four_languages_and_anything_else_to_english() {
        assert_eq!(UiLang::from_locale("pt_BR.UTF-8"), UiLang::Pt);
        assert_eq!(UiLang::from_locale("ja_JP.UTF-8"), UiLang::Ja);
        assert_eq!(UiLang::from_locale("zh_CN.UTF-8"), UiLang::Zh);
        assert_eq!(UiLang::from_locale("zh-TW"), UiLang::Zh);
        assert_eq!(UiLang::from_locale("en_US"), UiLang::En);
        assert_eq!(UiLang::from_locale("de_DE.UTF-8"), UiLang::En);
        assert_eq!(UiLang::from_locale("C"), UiLang::En);
        assert_eq!(UiLang::parse("ja"), Some(UiLang::Ja));
        assert_eq!(UiLang::parse("jp"), None);
    }
}
