//! Player interface: drawing primitives, icons and the fixed screens of `--ui-test`.

mod card;
pub mod draw;
pub mod icons;

pub use draw::Fonts;

/// A screen `--ui-test` can force, for captures with `--dump-frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Every drawing primitive at once: shapes, vignette, gradient, text and icons.
    Card,
    Barra,
    Pausa,
    Volume,
    Faixas,
    Info,
    Proximo,
    Config,
}

impl Screen {
    const NAMES: [(&str, Screen); 8] = [
        ("card", Screen::Card),
        ("barra", Screen::Barra),
        ("pausa", Screen::Pausa),
        ("volume", Screen::Volume),
        ("faixas", Screen::Faixas),
        ("info", Screen::Info),
        ("proximo", Screen::Proximo),
        ("config", Screen::Config),
    ];

    /// Parses a `--ui-test` argument, refusing screens that are not drawn yet.
    pub fn from_arg(name: &str) -> Result<Screen, String> {
        let Some(&(_, screen)) = Self::NAMES.iter().find(|(n, _)| *n == name) else {
            let names: Vec<&str> = Self::NAMES.iter().map(|(n, _)| *n).collect();
            return Err(format!(
                "--ui-test: tela desconhecida \"{name}\"; use {}",
                names.join(", ")
            ));
        };
        if !screen.implemented() {
            return Err(format!(
                "--ui-test: a tela \"{name}\" ainda não foi desenhada; por enquanto só card"
            ));
        }
        Ok(screen)
    }

    fn implemented(self) -> bool {
        matches!(self, Screen::Card)
    }
}

/// OSD words for `screen` at `width` x `height` pixels.
pub fn render(
    screen: Screen,
    width: u32,
    height: u32,
    fonts: &mut Fonts,
) -> Result<Vec<u32>, String> {
    match screen {
        Screen::Card => card::render(width, height, fonts),
        other => Err(format!("--ui-test: {other:?} ainda não foi desenhada")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_test_accepts_card_and_refuses_future_and_unknown_screens() {
        assert_eq!(Screen::from_arg("card"), Ok(Screen::Card));
        for name in [
            "barra", "pausa", "volume", "faixas", "info", "proximo", "config",
        ] {
            let error = Screen::from_arg(name).unwrap_err();
            assert!(error.contains("ainda não"), "{error}");
        }
        let error = Screen::from_arg("menu").unwrap_err();
        assert!(
            error.contains("desconhecida") && error.contains("config"),
            "{error}"
        );
    }
}
