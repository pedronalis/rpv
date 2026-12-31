//! What the stats overlay (`i`) reads each refresh: the interpolation and the restoration as they
//! run, and why either is off.
use crate::{
    interp::{Kind, Mode},
    neural::{FullOff, Net, NetOff},
};
use std::time::{Duration, Instant};

/// Typed engine failure or refusal reason surfaced to the UI (technical details go to `stderr`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineReason {
    OutOfMemory,
    ModelMissing,
    SelfTestFailed,
    CouldNotKeepUp,
    BesideRestoration,
    MotionUnavailable,
    NoOpticalFlow,
    Unsupported,
    Failed,
}

impl EngineReason {
    pub const ALL: &'static [Self] = &[
        Self::OutOfMemory,
        Self::ModelMissing,
        Self::SelfTestFailed,
        Self::CouldNotKeepUp,
        Self::BesideRestoration,
        Self::MotionUnavailable,
        Self::NoOpticalFlow,
        Self::Unsupported,
        Self::Failed,
    ];

    /// Maps an engine/Vulkan error string into a localized UI reason while keeping raw text on `stderr`.
    pub fn classify(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("out of device memory")
            || lower.contains("out_of_device_memory")
            || lower.contains("out_of_host_memory")
            || lower.contains("out of video memory")
            || lower.contains("out of memory")
            // `rpv_nn::Error::TooLarge` and the plain text of a `vk::Result`.
            || lower.contains("toolarge")
            || lower.contains("memory allocation has failed")
        {
            Self::OutOfMemory
        } else if lower.contains("self-test") {
            Self::SelfTestFailed
        } else if lower.contains("optical flow") || lower.contains("no flow") {
            Self::NoOpticalFlow
        } else if lower.contains("beside restoration") || lower.contains("restoration network runs")
        {
            Self::BesideRestoration
        } else if lower.contains("keep up")
            || lower.contains("above the")
            || lower.contains("slice refreshes")
        {
            Self::CouldNotKeepUp
        } else if lower.contains("models directory")
            || lower.contains("manifest")
            || lower.contains(".json")
            || lower.contains(".rpvnn")
            || lower.contains("model missing")
        {
            Self::ModelMissing
        } else if lower.contains("motion engine") {
            Self::MotionUnavailable
        } else if lower.contains("unsupported") || lower.contains("not supported") {
            Self::Unsupported
        } else {
            Self::Failed
        }
    }
}

/// The bytes a plan asked for when the card had no room for it, from the error's own text.
pub fn bytes_asked(message: &str) -> Option<u64> {
    let (_, needed) = message.split_once("TooLarge { needed: ")?;
    needed.split(',').next()?.parse().ok()
}

/// Why video is drawn without the image graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QualityOff {
    /// `image-quality` is off in the settings.
    Setting,
    /// The device has no Vulkan Video decoding (or no timeline semaphores).
    NoVideoDecode,
    /// The device cannot draw into float images.
    NoFloat,
    /// The graph failed while playing: its typed reason.
    Failed(EngineReason),
}

/// Why the image graph is off when the device is made: none when it draws.
pub fn quality_off(requested: bool, video_decode: bool, float_ok: bool) -> Option<QualityOff> {
    if !requested {
        Some(QualityOff::Setting)
    } else if !video_decode {
        Some(QualityOff::NoVideoDecode)
    } else if !float_ok {
        Some(QualityOff::NoFloat)
    } else {
        None
    }
}

/// Why the interpolation that runs is not the setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterpOff {
    /// The setting is off.
    Setting,
    /// The requested motion mode cannot run with this image configuration.
    Quality(QualityOff),
    /// The motion engine could not start or failed: its typed reason.
    Engine(EngineReason),
    /// The restoration network could not keep up beside it (image quality wins:
    /// `neural::late_step`).
    BesideNetwork,
    /// "all" on anime runs as the camera mode.
    Full(FullOff),
}

/// Why the interpolation that runs is not `setting`, first reason first: the setting itself, the
/// image graph, the motion engine, then what the GPU side decided this refresh (`applied`).
pub fn interp_off(
    setting: Mode,
    quality: Option<&QualityOff>,
    engine: Option<EngineReason>,
    applied: Option<&InterpOff>,
) -> Option<InterpOff> {
    if setting == Mode::Off {
        Some(InterpOff::Setting)
    } else if let Some(q) = quality {
        Some(InterpOff::Quality(q.clone()))
    } else if let Some(e) = engine {
        Some(InterpOff::Engine(e))
    } else {
        applied.cloned()
    }
}

/// The picture mode chosen in settings (matching the Image ladder in `Settings::active`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageMode {
    #[default]
    Original,
    Basic,
    Debanded,
    Restored,
    Redrawn,
}

impl ImageMode {
    /// Derives the active picture mode from `image_quality` and its option flags.
    pub fn from_options(enabled: bool, opts: &crate::image_quality::Options) -> Self {
        if !enabled {
            Self::Original
        } else if opts.neural != crate::neural::NeuralKey::Off {
            Self::Redrawn
        } else if opts.clean
            || opts.dering
            || opts.denoise
            || opts.grain_guard
            || opts.grain
            || opts.chroma_guided
        {
            Self::Restored
        } else if opts.deband {
            Self::Debanded
        } else {
            Self::Basic
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Basic => "basic",
            Self::Debanded => "debanded",
            Self::Restored => "restored",
            Self::Redrawn => "redrawn",
        }
    }
}

/// The snapshot the overlay draws, filled each refresh by the player and its GPU side.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub interp_setting: Mode,
    /// The mode that runs (`Off` when none does) and whether it is "rife2x".
    pub interp: Mode,
    pub rife2x: bool,
    pub interp_stride: u8,
    pub interp_off: Option<InterpOff>,
    /// The motion engine is being built: nothing is invented yet.
    pub interp_preparing: bool,
    /// In-between pictures shown, and pairs not ready at their instant (the real picture shown),
    /// over the last whole second.
    pub invented_per_s: u32,
    pub late_per_s: u32,
    /// Pairs not ready at their instant since the file opened.
    pub late: u64,
    /// Refreshes that showed no new picture since the file opened.
    pub missed: u64,
    pub quality_off: Option<QualityOff>,
    /// Picture mode selected in settings, independent of runtime fallbacks.
    pub image_mode: ImageMode,
    /// True while the linear-float image graph is built and drawing the current frames.
    pub image_active: bool,
    /// True while shader restoration stages (`restored_buffer`) are active in the graph.
    pub image_restore_active: bool,
    /// True when the current video frame bypassed the quality graph because of non-zero rotation.
    pub image_rotated: bool,
    /// The network chosen and the source extent it runs at, its plan ready or not.
    pub net: Option<(Net, [u32; 2])>,
    /// Why no network runs (or not yet); none while `net` runs.
    pub net_off: Option<NetOff>,
    /// The first network wanted, given up for this file (the 2x one before the 1x in its place).
    pub net_skipped: Option<(Net, NetOff)>,
    /// The network's measured cost per frame: the sum of its steps, measured when its plan was made.
    pub net_ms: Option<f64>,
    /// Frames whose network finished in time / were shown classic, over the last whole second,
    /// and the late ones since the file opened.
    pub net_done_per_s: u32,
    pub net_late_per_s: u32,
    pub net_late: u64,
    /// Fixed-rate VBlank clock lock (`DisplaySync`), active only in `Mode::Steady`.
    pub display_sync: Option<crate::display_sync::CadenceLock>,
    /// True when linear-light temporal oversample blended two frames on the active refresh.
    pub steady_oversample_active: bool,
    window: Window,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Window {
    start: Option<Instant>,
    invented: u32,
    late: u32,
    /// The network's counts (done, late) when the window began.
    net: Option<(u64, u64)>,
}

/// A window longer than this (a pause, a stall) is dropped instead of published.
const WINDOW_MAX: Duration = Duration::from_millis(1500);

impl Stats {
    /// Counts one refresh that showed `kind` while playing (a held refresh is not counted), at
    /// `now`, with the network's frame counts so far (done, late; any running total). Each whole
    /// second publishes its rates.
    pub fn count(&mut self, kind: Kind, now: Instant, net: (u64, u64)) {
        let w = &mut self.window;
        let start = *w.start.get_or_insert(now);
        let base = *w.net.get_or_insert(net);
        match kind {
            Kind::Interp => w.invented += 1,
            Kind::LatePair => {
                w.late += 1;
                self.late += 1;
            }
            _ => {}
        }
        let took = now.saturating_duration_since(start);
        if took < Duration::from_secs(1) {
            return;
        }
        if took <= WINDOW_MAX {
            let rate = |n: u64| (n as f64 / took.as_secs_f64()).round() as u32;
            let done = net.0.saturating_sub(base.0);
            let late = net.1.saturating_sub(base.1);
            self.invented_per_s = rate(u64::from(w.invented));
            self.late_per_s = rate(u64::from(w.late));
            self.net_done_per_s = rate(done);
            self.net_late_per_s = rate(late);
            self.net_late += late;
        }
        self.window = Window {
            start: Some(now),
            net: Some(net),
            ..Window::default()
        };
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StateKey {
    interp_setting: Mode,
    interp: Mode,
    rife2x: bool,
    interp_stride: u8,
    interp_off: Option<InterpOff>,
    interp_preparing: bool,
    image_mode: ImageMode,
    image_active: bool,
    image_restore_active: bool,
    image_rotated: bool,
    quality_off: Option<QualityOff>,
    net: Option<(Net, [u32; 2])>,
    net_off: Option<NetOff>,
    net_skipped: Option<(Net, NetOff)>,
    net_ms_tenths: Option<i64>,
    display_sync_key: Option<(crate::display_sync::LockKind, u32, bool)>,
}

impl Stats {
    pub fn matches_state_key(&self, key: &StateKey) -> bool {
        self.interp_setting == key.interp_setting
            && self.interp == key.interp
            && self.rife2x == key.rife2x
            && self.interp_stride == key.interp_stride
            && self.interp_off == key.interp_off
            && self.interp_preparing == key.interp_preparing
            && self.image_mode == key.image_mode
            && self.image_active == key.image_active
            && self.image_restore_active == key.image_restore_active
            && self.image_rotated == key.image_rotated
            && self.quality_off == key.quality_off
            && self.net == key.net
            && self.net_off == key.net_off
            && self.net_skipped == key.net_skipped
            && self.net_ms.map(|ms| (ms * 10.0).round() as i64) == key.net_ms_tenths
            && self.display_sync.map(|d| {
                (
                    d.kind,
                    (d.ratio * 100.0).round() as u32,
                    self.steady_oversample_active,
                )
            }) == key.display_sync_key
    }

    pub fn state_key(&self) -> StateKey {
        StateKey {
            interp_setting: self.interp_setting,
            interp: self.interp,
            rife2x: self.rife2x,
            interp_stride: self.interp_stride,
            interp_off: self.interp_off.clone(),
            interp_preparing: self.interp_preparing,
            image_mode: self.image_mode,
            image_active: self.image_active,
            image_restore_active: self.image_restore_active,
            image_rotated: self.image_rotated,
            quality_off: self.quality_off.clone(),
            net: self.net,
            net_off: self.net_off.clone(),
            net_skipped: self.net_skipped.clone(),
            net_ms_tenths: self.net_ms.map(|ms| (ms * 10.0).round() as i64),
            display_sync_key: self.display_sync.map(|d| {
                (
                    d.kind,
                    (d.ratio * 100.0).round() as u32,
                    self.steady_oversample_active,
                )
            }),
        }
    }

    /// The snapshot without its counters, on one line: the log says it when it changes.
    pub fn state(&self) -> String {
        let sync = match self.display_sync {
            Some(d) => format!(
                "{:?} {:.2}x speed={:.6} oversample={}",
                d.kind, d.ratio, d.speed, self.steady_oversample_active
            ),
            None => "none".into(),
        };
        format!(
            "interp {}->{}{} stride={} off={:?} preparing={} sync=({sync}) | image mode={} active={} restore={} rotated={} off={:?} | net {:?} off={:?} skipped={:?} ms={:?}",
            self.interp_setting.name(),
            self.interp.name(),
            if self.rife2x { " (rife2x)" } else { "" },
            self.interp_stride,
            self.interp_off,
            self.interp_preparing,
            self.image_mode.name(),
            self.image_active,
            self.image_restore_active,
            self.image_rotated,
            self.quality_off,
            self.net,
            self.net_off,
            self.net_skipped,
            self.net_ms.map(|ms| (ms * 10.0).round() / 10.0),
        )
    }
    /// A file was opened: every count starts over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_graph_is_off_for_its_first_missing_need() {
        assert_eq!(quality_off(false, false, false), Some(QualityOff::Setting));
        assert_eq!(
            quality_off(true, false, true),
            Some(QualityOff::NoVideoDecode)
        );
        assert_eq!(quality_off(true, true, false), Some(QualityOff::NoFloat));
        assert_eq!(quality_off(true, true, true), None);
    }

    #[test]
    fn a_full_card_is_never_called_an_engine_error() {
        use ash::vk::Result as Vk;
        let too_large = rpv_nn::Error::TooLarge {
            needed: 83_654_720,
            budget: 46_137_344,
        }
        .to_string();
        assert_eq!(bytes_asked(&too_large), Some(83_654_720));
        for message in [
            too_large,
            rpv_nn::Error::Vulkan(Vk::ERROR_OUT_OF_DEVICE_MEMORY).to_string(),
            Vk::ERROR_OUT_OF_DEVICE_MEMORY.to_string(),
            Vk::ERROR_OUT_OF_HOST_MEMORY.to_string(),
        ] {
            assert_eq!(
                EngineReason::classify(&message),
                EngineReason::OutOfMemory,
                "{message}"
            );
        }
        let lost = Vk::ERROR_DEVICE_LOST.to_string();
        assert_eq!(EngineReason::classify(&lost), EngineReason::Failed);
        assert_eq!(bytes_asked(&lost), None);
    }

    #[test]
    fn camera_can_run_on_original_without_bypassing_device_or_engine_failures() {
        use crate::interp::Target;
        let original = Some(&QualityOff::Setting);
        for mode in [Mode::Camera, Mode::Steady] {
            assert_eq!(Target::for_image(mode, original, true), Ok(Target::Video));
            assert_eq!(
                Target::for_image(mode, original, false),
                Err(&QualityOff::Setting)
            );
        }
        for mode in [Mode::Off, Mode::All] {
            assert_eq!(
                Target::for_image(mode, original, true),
                Err(&QualityOff::Setting)
            );
        }
        for mode in [Mode::Off, Mode::Steady, Mode::Camera, Mode::All] {
            assert_eq!(Target::for_image(mode, None, true), Ok(Target::Canvas));
        }
        for reason in [
            QualityOff::NoVideoDecode,
            QualityOff::NoFloat,
            QualityOff::Failed(EngineReason::Failed),
        ] {
            assert_eq!(
                Target::for_image(Mode::Camera, Some(&reason), true),
                Err(&reason)
            );
        }
        let blocker = Target::for_image(Mode::Camera, original, true).err();
        assert_eq!(
            interp_off(Mode::Camera, blocker, Some(EngineReason::Failed), None),
            Some(InterpOff::Engine(EngineReason::Failed))
        );
    }

    #[test]
    fn the_interpolation_reason_takes_the_first_cause_in_the_chain() {
        let q = QualityOff::NoVideoDecode;
        let gpu = InterpOff::BesideNetwork;
        // The setting off wins over everything after it.
        assert_eq!(
            interp_off(Mode::Off, Some(&q), Some(EngineReason::Failed), Some(&gpu)),
            Some(InterpOff::Setting)
        );
        assert_eq!(
            interp_off(
                Mode::Camera,
                Some(&q),
                Some(EngineReason::Failed),
                Some(&gpu)
            ),
            Some(InterpOff::Quality(q.clone()))
        );
        assert_eq!(
            interp_off(
                Mode::Camera,
                None,
                Some(EngineReason::NoOpticalFlow),
                Some(&gpu)
            ),
            Some(InterpOff::Engine(EngineReason::NoOpticalFlow))
        );
        assert_eq!(interp_off(Mode::Camera, None, None, Some(&gpu)), Some(gpu));
        let full = InterpOff::Full(FullOff::Restoration);
        assert_eq!(interp_off(Mode::All, None, None, Some(&full)), Some(full));
        assert_eq!(interp_off(Mode::All, None, None, None), None);
    }

    #[test]
    fn each_whole_second_publishes_its_rates_and_a_pause_publishes_nothing() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Stats::default();
        // 165 refreshes in a second: 120 invented, 5 late pairs, 40 source pictures.
        for i in 0..165u64 {
            let kind = match i % 33 {
                0 => Kind::LatePair,
                n if n < 25 => Kind::Interp,
                _ => Kind::Source,
            };
            s.count(kind, at(i * 1000 / 165), (i / 7, i / 80));
        }
        assert_eq!(
            (s.invented_per_s, s.late_per_s),
            (0, 0),
            "not a whole second yet"
        );
        s.count(Kind::Source, at(1000), (24, 2));
        assert_eq!(s.invented_per_s, 120);
        assert_eq!((s.late_per_s, s.late), (5, 5));
        assert_eq!((s.net_done_per_s, s.net_late_per_s, s.net_late), (24, 2, 2));
        // A pause of three seconds: its window is dropped, the rates stay, the totals too.
        s.count(Kind::Interp, at(4000), (24, 2));
        assert_eq!((s.invented_per_s, s.late, s.net_late), (120, 5, 2));
        // A new file starts over.
        s.reset();
        assert_eq!(s, Stats::default());
    }

    #[test]
    fn image_mode_tracks_presets_and_partial_shader_combinations() {
        use crate::{image_quality::Options, neural::NeuralKey};
        let off = Options::default();
        assert_eq!(ImageMode::from_options(false, &off), ImageMode::Original);
        assert_eq!(ImageMode::from_options(true, &off), ImageMode::Basic);

        let debanded = Options {
            deband: true,
            ..Options::default()
        };
        assert_eq!(
            ImageMode::from_options(true, &debanded),
            ImageMode::Debanded
        );

        let restored = Options {
            deband: true,
            clean: true,
            dering: true,
            grain_guard: true,
            grain: true,
            chroma_guided: true,
            ..Options::default()
        };
        assert_eq!(
            ImageMode::from_options(true, &restored),
            ImageMode::Restored
        );

        for partial in [
            Options {
                clean: true,
                ..Options::default()
            },
            Options {
                dering: true,
                ..Options::default()
            },
            Options {
                denoise: true,
                ..Options::default()
            },
            Options {
                grain_guard: true,
                ..Options::default()
            },
            Options {
                grain: true,
                ..Options::default()
            },
            Options {
                chroma_guided: true,
                ..Options::default()
            },
        ] {
            assert_eq!(ImageMode::from_options(true, &partial), ImageMode::Restored);
        }

        let redrawn = Options {
            neural: NeuralKey::Auto,
            ..restored
        };
        assert_eq!(ImageMode::from_options(true, &redrawn), ImageMode::Redrawn);
        assert_eq!(
            ImageMode::from_options(false, &redrawn),
            ImageMode::Original
        );
        assert_eq!(ImageMode::Redrawn.name(), "redrawn");
    }
}
