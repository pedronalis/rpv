//! Player interface: drawing primitives, icons, the controls layout and the fixed screens of
//! `--ui-test`.

mod card;
pub mod data;
pub mod draw;
pub mod episode;
mod home;
pub mod icons;
pub mod layout;
mod looks;
mod panels;
pub mod shortcuts;
pub mod text;
pub(crate) mod track_names;

pub use data::{
    AudioModeView, Chapter, ChipAction, ClockTime, Countdown, FitView, HomeView, LanguageChoice,
    LooksPage, NameEdit, NextUp, Notice, Panel, Recent, SettingsView, StatusChip, TrackItem,
    UiData, UiState, UpdateUi,
};
pub use draw::Fonts;
pub use episode::Episode;
pub use layout::{Action, DrawItem, HitRect, LookOp, layout};
pub use text::{Msg, UiLang};

/// The interface drawn over one screen: OSD words and the areas a click acts on.
pub fn draw(
    state: &UiState,
    data: &UiData,
    screen: (u32, u32),
    fonts: &mut Fonts,
) -> Result<(Vec<u32>, Vec<HitRect>), String> {
    fonts.begin_frame(screen, data.scale_factor);
    fonts.set_lang(data.lang);
    match draw_frame(state, data, screen, fonts) {
        Err(e) if e == draw::GLYPH_ATLAS_FULL => {
            // Canvas keys include face indices and atlas coordinates. Retry
            // only after dropping the entire failed layout and its click areas.
            // A frame that cannot fit by itself must still return its error.
            fonts.discard_rasters();
            draw_frame(state, data, screen, fonts)
        }
        result => result,
    }
}

fn draw_frame(
    state: &UiState,
    data: &UiData,
    screen: (u32, u32),
    fonts: &mut Fonts,
) -> Result<(Vec<u32>, Vec<HitRect>), String> {
    let mut error = None;
    let (items, hits) = layout(state, data, screen, &mut |style, text, tracking| {
        fonts.advance(style, text, tracking).unwrap_or_else(|e| {
            error.get_or_insert(e);
            0.0
        })
    });
    if let Some(e) = error {
        return Err(e);
    }
    Ok((draw::paint(screen.0, screen.1, &items, fonts)?, hits))
}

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
    /// The start screen over the newest unfinished file, with two more and "Abrir".
    Inicio,
    /// The start screen before anything was watched.
    Primeira,
    /// A file dragged over the start screen.
    Arraste,
    /// The settings at their subtitle section.
    Leg,
    /// The settings copying the episode's subtitle style.
    Copia,
    /// The page of subtitle looks with the font list open.
    Fonte,
    /// The measuring screen on a new card, once the settings fit.
    Ajuste,
    /// The measuring screen halfway, two choices given up.
    AjusteMeio,
    /// Dedicated Audio Mode screen for audio-only files.
    Audio,
    /// Keyboard shortcuts help modal (`?` / `F1`).
    Ajuda,
}

/// The fixtures' saved looks: the mockup's "Meu anime", and the one copied from Bokurano 18.
fn looks(copied: bool) -> Vec<crate::sub_style::SubStyle> {
    use crate::settings::SubSize;
    use crate::sub_style::{Backdrop, Blur, Outline, Rgb, Shadow, SubStyle};
    let mine = SubStyle {
        name: "Meu anime".into(),
        family: "Noto Sans".into(),
        weight: 700,
        italic: false,
        size: SubSize::Medium,
        color: Rgb(0xFF, 0xF1, 0xA0),
        outline: Outline::Thin,
        outline_color: Rgb(0, 0, 0),
        shadow: Shadow::Soft,
        backdrop: Backdrop::None,
        blur: Blur::None,
    };
    let mut looks = vec![mine];
    if copied {
        looks.push(SubStyle {
            name: "Bokurano".into(),
            family: "Open Sans".into(),
            weight: 700,
            italic: false,
            size: SubSize::Large,
            color: Rgb(0xF4, 0xF1, 0xE6),
            outline: Outline::Thick,
            outline_color: Rgb(0x1B, 0x24, 0x40),
            shadow: Shadow::Strong,
            backdrop: Backdrop::None,
            blur: Blur::None,
        });
    }
    looks
}

impl Screen {
    const NAMES: [(&str, Screen); 18] = [
        ("card", Screen::Card),
        ("barra", Screen::Barra),
        ("pausa", Screen::Pausa),
        ("volume", Screen::Volume),
        ("faixas", Screen::Faixas),
        ("info", Screen::Info),
        ("proximo", Screen::Proximo),
        ("config", Screen::Config),
        ("inicio", Screen::Inicio),
        ("primeira", Screen::Primeira),
        ("arraste", Screen::Arraste),
        ("leg", Screen::Leg),
        ("copia", Screen::Copia),
        ("fonte", Screen::Fonte),
        ("ajuste", Screen::Ajuste),
        ("ajuste-meio", Screen::AjusteMeio),
        ("audio", Screen::Audio),
        ("ajuda", Screen::Ajuda),
    ];

    fn settings_shown(self) -> bool {
        matches!(
            self,
            Screen::Config | Screen::Leg | Screen::Copia | Screen::Fonte
        )
    }

    /// Parses a `--ui-test` argument.
    pub fn from_arg(name: &str) -> Result<Screen, String> {
        let Some(&(_, screen)) = Self::NAMES.iter().find(|(n, _)| *n == name) else {
            let names: Vec<&str> = Self::NAMES.iter().map(|(n, _)| *n).collect();
            return Err(format!(
                "--ui-test: tela desconhecida \"{name}\"; use {}",
                names.join(", ")
            ));
        };
        Ok(screen)
    }

    /// The mockup's state and data for a screen drawn by [`layout`], and the instant of the
    /// episode its background frame comes from.
    pub fn fixture(self, screen: (u32, u32)) -> Option<(UiState, UiData, f64)> {
        self.fixture_in(screen, UiLang::Pt)
    }
    /// [`Self::fixture`] with the episode named as a viewer of `lang` would find it.
    pub fn fixture_in(self, screen: (u32, u32), lang: UiLang) -> Option<(UiState, UiData, f64)> {
        if let Some(data) = self.home() {
            // Bokurano 18 where it was left, behind the start screen.
            return Some((UiState::default(), UiData { lang, ..data }, 64.39));
        }
        // The countdown screen shows 23:05 over the picture at 16:44, as the mockup does.
        let (position, clock, paused) = match self {
            Screen::Barra => (
                655.0,
                ClockTime {
                    hour: 11,
                    minute: 32,
                },
                false,
            ),
            Screen::Pausa => (
                312.0,
                ClockTime {
                    hour: 11,
                    minute: 20,
                },
                true,
            ),
            Screen::Volume | Screen::Info => (1004.0, ClockTime::default(), false),
            Screen::Faixas
            | Screen::Config
            | Screen::Leg
            | Screen::Copia
            | Screen::Fonte
            | Screen::Ajuste
            | Screen::AjusteMeio
            | Screen::Audio
            | Screen::Ajuda => (312.0, ClockTime::default(), false),
            Screen::Proximo => (1385.0, ClockTime::default(), false),
            Screen::Card | Screen::Inicio | Screen::Primeira | Screen::Arraste => return None,
        };
        let instant = if self == Screen::Proximo {
            1004.0
        } else {
            position
        };
        let track = |id: u32, name: &str, detail: &str, active: bool| TrackItem {
            id: Some(id),
            name: name.into(),
            detail: Some(detail.into()),
            active,
            secondary: false,
            external: false,
        };
        let named = |code: &str| data::language_name(code, lang).unwrap_or_default();
        let (serie, titulo) = match lang {
            UiLang::Ja => ("ぼくらの", "現実"),
            UiLang::Zh => ("我们的", "现实"),
            UiLang::En => ("Bokurano", "Reality"),
            UiLang::Pt => ("Bokurano", "Realidade"),
        };
        let por = Some("por".to_owned());
        let data = UiData {
            episode: Episode {
                serie: Some(serie.into()),
                numero: Some(18),
                titulo: Some(titulo.into()),
            },
            total: Some(24),
            position,
            duration: Some(1397.0),
            // Chapter names are the file's own data; the fixture's file is named in each language.
            chapters: [0.0, 90.0, 1307.0]
                .into_iter()
                .zip(match lang {
                    UiLang::Pt => ["Abertura", "Episódio", "Encerramento"],
                    UiLang::En => ["Opening", "Episode", "Ending"],
                    UiLang::Zh => ["片头", "正片", "片尾"],
                    UiLang::Ja => ["オープニング", "本編", "エンディング"],
                })
                .map(|(start, name)| Chapter {
                    start,
                    name: name.into(),
                })
                .collect(),
            tracks: data::tracks_text(Some((&por, &None)), Some((&por, &None)), None, lang),
            volume: 65,
            muted: false,
            night_mode: false,
            paused,
            clock,
            fullscreen: true,
            maximized: false,
            // Bokurano 18's streams, as `track_items` names them.
            audio: vec![
                track(1, &named("por"), "Álamo AC3 2.0", true),
                track(2, &named("jpn"), "AC3 2.0", false),
            ],
            audio_fallback_detail: None,
            subtitles: vec![
                track(3, &named("por"), "Joseph, Hakamatsu & markubex", true),
                track(4, &named("eng"), "Dekinai", false),
                TrackItem {
                    id: None,
                    name: Msg::NoSubtitles.text(lang).into(),
                    detail: None,
                    active: false,
                    secondary: false,
                    external: false,
                },
            ],
            // State 1 of the overlay's mock: everything working on a 1080p anime at 165 Hz.
            info: (self == Screen::Info).then(|| {
                let facts = data::MediaFacts {
                    file_name: "Bokurano 18 - Realidade.mkv".into(),
                    video: Some(data::VideoFacts {
                        codec: "H.264".into(),
                        width: 1920,
                        height: 1080,
                        frame_rate: Some(24000.0 / 1001.0),
                        bits: Some(8),
                        ..Default::default()
                    }),
                    screen: Some(data::ScreenFacts {
                        width: 2560,
                        height: 1440,
                        refresh_hz: Some(165.0),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let mut stats = crate::stats::Stats::default();
                stats.interp_setting = crate::interp::Mode::Camera;
                stats.interp = crate::interp::Mode::Camera;
                stats.invented_per_s = 7;
                stats.image_mode = crate::stats::ImageMode::Redrawn;
                stats.image_active = true;
                stats.image_restore_active = true;
                stats.net = Some((crate::neural::Net::Restore1xAnime, [1920, 1080]));
                stats.net_ms = Some(3.7);
                data::pipeline(&facts, &stats, false, lang)
            }),
            settings: self.settings_shown().then(|| {
                // The mockup's choices: Japanese audio first, Portuguese subtitles, image
                // quality and debanding on, medium subtitles at the bottom.
                let language = |code: &str| LanguageChoice {
                    code: code.into(),
                    name: named(code),
                    ranked: true,
                };
                let values = crate::settings::Settings {
                    audio_lang: ["jpn", "ja", "por", "pt", "eng", "en"]
                        .map(Into::into)
                        .into(),
                    sub_lang: ["por", "pt", "eng", "en"].map(Into::into).into(),
                    image_quality: true,
                    image_deband: true,
                    image_clean: false,
                    image_dering: false,
                    image_denoise: false,
                    image_grain_guard: false,
                    image_edge_upscale: false,
                    image_neural: crate::neural::NeuralKey::Anime,
                    image_grain: false,
                    image_chroma_guided: false,
                    hdr_output: true,
                    measure_peak: true,
                    hwdec: true,
                    sub_size: crate::settings::SubSize::Medium,
                    sub_position: crate::settings::SubPosition::Bottom,
                    autoplay_next: true,
                    resume: true,
                    click_pause: true,
                    still_lock: false,
                    pacing: Default::default(),
                    // The engine refuses "Completa" and runs the camera mode.
                    interp: crate::interp::Mode::All,
                    steady_oversample: true,
                    cadence_dedup: true,
                    deinterlace: true,
                    ui_lang: Some(lang),
                    sub_style: if self == Screen::Copia {
                        "Bokurano".into()
                    } else {
                        "Meu anime".into()
                    },
                    sub_style_ass: false,
                    sub_scale: 100,
                    sub_offset: 0,
                    sub_use_margins: false,
                    sub_hdr_nits: 203,
                    sub_secondary_mode: Default::default(),
                    sub_secondary_style: None,
                    sub_strip_sdh: false,
                    auto_update: true,
                    keep_open: true,
                    night_mode: false,
                    volume: 65,
                };
                SettingsView {
                    audio: vec![language("jpn"), language("por"), language("eng")],
                    subtitle: vec![language("por"), language("eng")],
                    looks: crate::sub_style::all(&looks(self == Screen::Copia), values.sub_size),
                    values,
                    full_refused: true,
                    // The mockup's fonts, the look's first.
                    families: [
                        "Atkinson Hyperlegible",
                        "Comfortaa",
                        "Inter",
                        "Lato",
                        "Montserrat",
                        "Noto Sans",
                        "Noto Sans CJK JP",
                        "Open Sans",
                        "Oswald",
                        "Source Serif 4",
                    ]
                    .map(Into::into)
                    .into(),
                    can_copy: true,
                    folder_content: Some(data::FolderContentUi::CanRemember),
                    folder_sub_ass: Some(data::FolderSubAssUi::CanRemember),
                }
            }),
            next: (self == Screen::Proximo).then(|| NextUp {
                episode: Episode {
                    serie: Some("Bokurano".into()),
                    numero: Some(19),
                    titulo: Some("Mãe".into()),
                },
                remaining: 8.0,
            }),
            home: None,
            dragging: None,
            lang,
            scale_factor: 1.0,
            version: None,
            update: UpdateUi::None,
            fit: self.fit_view(),
            audio_only: self == Screen::Audio,
            audio_mode: (self == Screen::Audio).then(|| data::AudioModeView {
                cover: None,
                title: "Uninstall (TV Size)".into(),
                subtitle: Some("Chiaki Ishikawa".into()),
                detail: Some("FLAC · 2.0 · 48 kHz".into()),
            }),
            status_chips: if self == Screen::Audio {
                vec![
                    StatusChip {
                        label: "1.25×".into(),
                        action: ChipAction::ResetSpeed,
                    },
                    StatusChip {
                        label: Msg::ChipLoop.text(lang).into(),
                        action: ChipAction::ToggleLoop,
                    },
                ]
            } else {
                Vec::new()
            },
            screenshot_name: None,
            ab_split: None,
        };
        let mut data = data;
        if self == Screen::Audio {
            data.volume = 125;
            data.subtitles.clear();
            data.tracks = data::audio_text(&por, &None, lang).unwrap_or_default();
        }
        let mut state = UiState::default();
        // The controls show on every screen but the notice, which stands alone.
        let far = std::time::Instant::now() + std::time::Duration::from_secs(24 * 3600);
        match self {
            Screen::Volume => state.notice = Some((Notice::Volume, far)),
            Screen::Faixas => {
                // The mockup's one-column sheet opens the subtitles.
                state.panel = Panel::Tracks;
                state.section = 1;
            }
            Screen::Info => state.panel = Panel::Info,
            Screen::Ajuda => state.panel = Panel::Help,
            Screen::Config => state.panel = Panel::Settings,
            Screen::Leg | Screen::Copia | Screen::Fonte => {
                // On a one-column panel the page is the subtitle section.
                state.panel = Panel::Settings;
                state.section = 3;
                state.looks = if self == Screen::Fonte {
                    LooksPage::Fonts
                } else {
                    LooksPage::Open
                };
                state.font_scroll = -1.0;
            }
            Screen::Proximo => {
                state.next = Some(Countdown {
                    until: far,
                    held: None,
                })
            }
            // The measuring screen stands alone.
            Screen::Ajuste | Screen::AjusteMeio => {}
            _ => state.visible_until = Some(far),
        }
        if self == Screen::Barra {
            // The mockup's cursor over the line at 14:02 (842 s of 1397), wherever the window's
            // shape puts the line: its band is where a click seeks. Text measured at half an em
            // a character finds it within a few pixels of the real fonts.
            let (_, hits) = layout::layout(&state, &data, screen, &mut |style, text, _| {
                text.chars().count() as f32 * style.size * 0.5
            });
            if let Some(band) = hits
                .iter()
                .find(|h| h.action == Action::Seek)
                .map(|h| h.rect)
            {
                let scale = screen.1 as f32 / 1440.0;
                let y = if band.y + band.h as i32 >= screen.1 as i32 {
                    screen.1 as f32 - 8.0 * scale
                } else {
                    band.y as f32 + band.h as f32 / 2.0
                };
                state.hover = Some((band.x as f32 + 842.0 / 1397.0 * band.w as f32, y));
            }
        }
        Some((state, data, instant))
    }
}

impl Screen {
    /// The measuring screen of `telas/v2/variant-b`: a card that gives up Câmera, Leve,
    /// Redesenhada and Restaurada and fits at Desligada and Sem faixas.
    fn fit_view(self) -> Option<FitView> {
        use crate::settings::Key;
        let samples = match self {
            Screen::Ajuste => 143,
            Screen::AjusteMeio => 61,
            _ => return None,
        };
        // The load after each step down, and the sample it falls at.
        let levels = [(0, 1.32), (20, 1.17), (44, 1.03), (68, 0.907), (92, 0.524)];
        let level = |i: usize| {
            let k = levels.iter().rposition(|&(at, _)| at <= i).unwrap_or(0);
            let (_, load) = levels[k];
            let rest = (i as f32 * 0.9).sin() * 0.008 + (i as f32 * 0.37).sin() * 0.01;
            load + rest
        };
        let trace: Vec<f32> = (0..samples).map(level).collect();
        let drops = [
            (20, Key::Interp, 2),
            (44, Key::Interp, 1),
            (68, Key::ImageQuality, 4),
            (92, Key::ImageQuality, 3),
        ]
        .into_iter()
        .filter(|&(at, ..)| at < samples)
        .collect();
        let tick = crate::fit::TICK.as_secs_f32();
        Some(FitView {
            t: (samples - 1) as f32 * tick,
            tick,
            trace,
            drops,
            settled: (self == Screen::Ajuste).then_some((0, 2)),
            hold: if self == Screen::Ajuste { 0.3 } else { 0.0 },
        })
    }
    /// The start screens' data, as the mockups of 12 Nov show them: the three files left
    /// unfinished on the player's machine, the newest first.
    fn home(self) -> Option<UiData> {
        let recent =
            |serie: &str, numero, titulo: Option<&str>, total, position, duration| Recent {
                episode: Episode {
                    serie: Some(serie.into()),
                    numero: Some(numero),
                    titulo: titulo.map(Into::into),
                },
                total,
                position,
                duration: Some(duration),
                picture: None,
                up_next: false,
            };
        let recents = match self {
            Screen::Inicio | Screen::Arraste => vec![
                recent("Bokurano", 18, Some("Realidade"), Some(24), 64.39, 1397.0),
                recent("Ao Ashi", 1, None, None, 120.78, 1468.0),
                recent("Black Clover", 3, None, None, 297.0, 1421.0),
            ],
            Screen::Primeira => Vec::new(),
            _ => return None,
        };
        Some(UiData {
            home: Some(HomeView { recents }),
            dragging: (self == Screen::Arraste).then(|| {
                Some(Episode {
                    serie: Some("Ao Ashi".into()),
                    numero: Some(2),
                    titulo: None,
                })
            }),
            ..Default::default()
        })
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
        other => match other.fixture_in((width, height), fonts.lang()) {
            Some((state, data, _)) => Ok(draw(&state, &data, (width, height), fonts)?.0),
            None => Err(format!("--ui-test: {other:?} ainda não foi desenhada")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_test_accepts_the_seven_screens_and_the_card_and_refuses_unknown_ones() {
        assert_eq!(Screen::from_arg("card"), Ok(Screen::Card));
        assert_eq!(Screen::from_arg("barra"), Ok(Screen::Barra));
        assert_eq!(Screen::from_arg("pausa"), Ok(Screen::Pausa));
        assert_eq!(Screen::from_arg("volume"), Ok(Screen::Volume));
        assert_eq!(Screen::from_arg("faixas"), Ok(Screen::Faixas));
        assert_eq!(Screen::from_arg("info"), Ok(Screen::Info));
        assert_eq!(Screen::from_arg("proximo"), Ok(Screen::Proximo));
        assert_eq!(Screen::from_arg("config"), Ok(Screen::Config));
        assert_eq!(Screen::from_arg("inicio"), Ok(Screen::Inicio));
        assert_eq!(Screen::from_arg("primeira"), Ok(Screen::Primeira));
        assert_eq!(Screen::from_arg("arraste"), Ok(Screen::Arraste));
        assert_eq!(Screen::from_arg("leg"), Ok(Screen::Leg));
        assert_eq!(Screen::from_arg("copia"), Ok(Screen::Copia));
        let error = Screen::from_arg("menu").unwrap_err();
        assert!(
            error.contains("desconhecida") && error.contains("config"),
            "{error}"
        );
    }

    #[test]
    fn japanese_and_chinese_episode_names_draw_on_every_player_screen() {
        for lang in [UiLang::Ja, UiLang::Zh] {
            let mut fonts = Fonts::new(None);
            fonts.set_lang(lang);
            for screen in [Screen::Barra, Screen::Pausa, Screen::Info, Screen::Inicio] {
                let words = render(screen, 2560, 1440, &mut fonts).unwrap();
                assert!(words[1] > 0, "{lang:?} {screen:?}");
            }
            let (_, data, _) = Screen::Info.fixture_in((2560, 1440), lang).unwrap();
            assert_eq!(data.lang, lang);
            assert!(!data.episode.titulo.unwrap().is_ascii());
        }
    }

    #[test]
    fn resizing_the_home_screen_keeps_the_controls_and_click_targets() {
        let mut fonts = Fonts::new(None);
        let (state, mut data, _) = Screen::Inicio.fixture((3840, 2160)).unwrap();
        data.scale_factor = 1.5;
        // Reuse the same renderer throughout a drag. Large episode numbers use
        // one optical size and used to exhaust that face's atlas in a few dozen draws.
        for height in (2060..=2160).step_by(4) {
            let screen = (3840, height);
            let (words, hits) = draw(&state, &data, screen, &mut fonts).unwrap();
            assert!(words[1] > 0);
            for action in [
                Action::Continue,
                Action::Close,
                Action::Maximize,
                Action::OpenPicker,
            ] {
                assert!(
                    hits.iter().any(|h| h.action == action),
                    "{action:?} at {screen:?}"
                );
            }
        }
    }

    #[test]
    fn warm_ui_matches_fresh_rasters_and_hits_across_scale_and_screen_changes() {
        let mut warm = Fonts::new(None);
        for (view, width, scale) in [
            (Screen::Inicio, 1280, 1.5),
            (Screen::Inicio, 1281, 1.5),
            (Screen::Inicio, 1280, 1.0),
            (Screen::Barra, 1280, 1.5),
            (Screen::Inicio, 1280, 1.5),
        ] {
            let size = (width, 720);
            let (state, mut data, _) = view.fixture(size).unwrap();
            data.scale_factor = scale;
            if let Some(home) = &mut data.home {
                home.recents[1].episode.serie = Some("Uma série de títulos longos ".repeat(3));
            }
            let got = draw(&state, &data, size, &mut warm).unwrap();
            let fresh = draw(&state, &data, size, &mut Fonts::new(None)).unwrap();
            assert_eq!(got.1, fresh.1);
            assert!(got.0 == fresh.0, "{view:?} {size:?} at {scale}");
        }
    }

    #[test]
    fn mockup_screens_pack_inside_the_screen_at_every_height() {
        // Reuse each size's glyph cache across all screens.
        for (width, height) in [(2560, 1440), (1920, 1080), (3840, 2160), (1280, 1024)] {
            let mut fonts = Fonts::new(None);
            for screen in [
                Screen::Barra,
                Screen::Pausa,
                Screen::Volume,
                Screen::Faixas,
                Screen::Info,
                Screen::Proximo,
                Screen::Config,
                Screen::Inicio,
                Screen::Primeira,
                Screen::Arraste,
            ] {
                let words = render(screen, width, height, &mut fonts).unwrap();
                let count = words[1] as usize;
                let strips = (words.len() - 2 - 8 * count) / 256;
                // Each change of the picture uploads the atlases again: with 1 B/px glyph/icon
                // packing (4x smaller than before), each strip is 256 words (1024 bytes).
                let budget = if height > 1440 { 2048 } else { 1536 };
                let home = matches!(screen, Screen::Inicio | Screen::Primeira | Screen::Arraste);
                let budget = if home { 4096 } else { budget };
                let budget = if screen == Screen::Config {
                    budget.max(2048)
                } else {
                    budget
                };
                assert!(
                    strips <= budget,
                    "{screen:?} {width}x{height}: {strips} atlas strips"
                );
                for w in words[2..2 + 8 * count].as_chunks::<8>().0 {
                    let (x, y) = (w[0] as i32, w[1] as i32);
                    assert!(x >= 0 && y >= 0, "{screen:?} {w:?}");
                    // Text and icons sit inside; a corner vignette wider than a 5:4 screen
                    // runs past its edge, as in CSS, and the viewport clips it.
                    if w[7] & 255 == 3 {
                        assert!(
                            x + w[2] as i32 <= width as i32 && y + w[3] as i32 <= height as i32,
                            "{screen:?} {w:?}"
                        );
                        assert!(w[4] + w[2] <= 1024 && (w[5] + w[3]) as usize <= strips);
                    } else {
                        assert!(y + w[3] as i32 <= height as i32, "{screen:?} {w:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn interface_words_merge_over_subtitle_words() {
        let mut fonts = Fonts::new(None);
        let mut subtitle = draw::Canvas::new(640, 360);
        subtitle
            .text(
                &mut fonts,
                &draw::TextStyle::new(20.0, 400.0, draw::white(1.0)),
                "Olá",
                10,
                300,
            )
            .unwrap();
        let below = subtitle.pack(&fonts).unwrap();
        let above = render(Screen::Pausa, 640, 360, &mut fonts).unwrap();
        let merged = draw::merge(&below, &above).unwrap();
        let strips_below = ((below.len() - 2 - 8 * below[1] as usize) / 256) as u32;
        assert_eq!(merged[1], below[1] + above[1]);
        assert_eq!(merged.len(), below.len() + above.len() - 2);
        let item =
            |w: &[u32], i: usize| -> [u32; 8] { w[2 + 8 * i..10 + 8 * i].try_into().unwrap() };
        for i in 0..above[1] as usize {
            let (a, m) = (item(&above, i), item(&merged, below[1] as usize + i));
            let shift = if a[7] & 255 == 3 { strips_below } else { 0 };
            assert_eq!(m[5], a[5] + shift);
            assert_eq!((m[0], m[4], m[6], m[7]), (a[0], a[4], a[6], a[7]));
        }
    }
}
