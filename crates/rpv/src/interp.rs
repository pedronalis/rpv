//! Unified `RIFE-Canvas` interpolation state machine and camera-path smoothing.
//!
//! All modes (`Steady`, `Camera`, `All`, and `LockOnly` when `still_lock` is on) run on the
//! shared `RIFE-Canvas` engine managed by `Gpu`.
use crate::{
    motion_path::CameraPath,
    playback::{Frame, Playback, seconds},
};
use std::{collections::VecDeque, path::PathBuf, sync::OnceLock};

/// Whether pre-OSD screen-sized caching (`SavedCanvas`) and post-chain synthesis run.
/// Set `RPV_CHAIN_AHEAD=0` in the environment to revert to synchronous drawing for A/B proofs.
pub fn chain_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("RPV_CHAIN_AHEAD").is_some_and(|v| v == "0"))
}

/// Next source frame for sliced restoration: borrowed from `Playback`.
pub enum NextAhead<'a> {
    Borrowed(&'a Frame),
}
impl NextAhead<'_> {
    pub fn as_frame(&self) -> &Frame {
        match self {
            Self::Borrowed(f) => f,
        }
    }
    pub fn raw(&self) -> u64 {
        match self {
            Self::Borrowed(f) => f.identity(),
        }
    }
}

/// Unified `RIFE-Canvas` operating mode selected each refresh by `Gpu`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RifeRunMode {
    #[default]
    Off,
    Camera,
    All,
}

/// Parameters for unified `RIFE-Canvas` synthesis (`Camera` and `All`).
#[derive(Clone, Debug)]
pub struct CameraRifeSynth {
    pub id: u64,
    pub pts: i64,
    pub pair: (u64, u64),
    pub t: f32,
    pub stride: u8,
    pub is_pan: bool,
    pub run: u32,
}

/// Readback snapshot handed from `Gpu` (`CameraRife`) to `Interp` each refresh.
#[derive(Clone, Copy, Debug, Default)]
pub struct CameraRifeInput {
    pub pan_pair: Option<(u64, u64)>,
    pub is_pan: bool,
    pub is_dup: bool,
    pub is_cut: bool,
    pub run: u32,
    pub m_cam: f32,
    pub sigma_bg: f32,
    pub h_cam_xy: [f32; 2],
    pub rep_ready: bool,
    pub no_coop: bool,
    pub last_was_sliced: bool,
    pub pair_ready: bool,
    /// Distinct pair `(a_ns, b_ns)` spanning any skipped 2s/3s duplicates.
    pub span: Option<(i64, i64)>,
    /// Canonical pair-A identity (first frame of a held 2s/3s run) for reuse matching.
    pub canon_pair_a: Option<u64>,
    /// When `true` (`Mode::All`), admit every non-cut, non-duplicate pair.
    pub all_motion: bool,
}

/// Completed `Detect`-only report forwarded to [`Interp::ingest_rife_detections`].
#[derive(Clone, Copy, Debug)]
pub struct RifeDetection {
    pub a_id: u64,
    pub b_id: u64,
    pub a_ns: i64,
    pub b_ns: i64,
    pub global_xy: [f32; 2],
    pub is_cut: bool,
    pub is_dup: bool,
    pub follow: u32,
    pub still: u32,
}

impl RifeDetection {
    /// Camera-motion agreement ratio among background samples (`0.0..=1.0`).
    pub fn confidence(self) -> f32 {
        let total = self.follow.saturating_add(self.still);
        if total == 0 {
            0.0
        } else {
            self.follow as f32 / total as f32
        }
    }
}

/// Downsamples a CPU `VideoFrame` luma plane into a normalized `32x32` 8-bit-scaled thumbnail.
pub fn sample_luma_thumb_32x32(frame: &rpv_core::VideoFrame) -> [u16; 1024] {
    let mut out = [0u16; 1024];
    let Some(plane) = frame.planes.first() else {
        return out;
    };
    let w = frame.width as usize;
    let h = frame.height as usize;
    if w == 0 || h == 0 {
        return out;
    }
    let bd = frame.format.bit_depth();
    let is_16 = bd > 8;
    let shift = if bd == 10 && matches!(frame.format, rpv_core::PixelFormat::P010) {
        8
    } else if is_16 {
        bd.saturating_sub(8)
    } else {
        0
    };
    for ty in 0..32 {
        let y = (ty * h + h / 2) / 32;
        let y = y.min(h - 1);
        for tx in 0..32 {
            let x = (tx * w + w / 2) / 32;
            let x = x.min(w - 1);
            let sample = if is_16 {
                let at = y * plane.stride + x * 2;
                if at + 1 < plane.data.len() {
                    u16::from_le_bytes([plane.data[at], plane.data[at + 1]]) >> shift
                } else {
                    0
                }
            } else {
                let at = y * plane.stride + x;
                if at < plane.data.len() {
                    u16::from(plane.data[at])
                } else {
                    0
                }
            };
            out[ty * 32 + tx] = sample;
        }
    }
    out
}

/// Returns `true` when two CPU luma thumbnails represent a duplicate frame.
pub fn cpu_frames_duplicate(a: &[u16; 1024], b: &[u16; 1024]) -> bool {
    let mut sum = 0u64;
    let mut max = 0u16;
    for i in 0..1024 {
        let d = a[i].abs_diff(b[i]);
        sum += u64::from(d);
        if d > max {
            max = d;
        }
    }
    (sum as f32 / 1024.0) < 1.0 && f32::from(max) < 8.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    #[default]
    Off,
    /// Each source picture whole, only moved onto the camera's even path: no picture is invented.
    Steady,
    /// Only what follows the camera moves between pictures; drawings switch at their time.
    Camera,
    /// Every motion is interpolated (live action).
    All,
}
impl Mode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "steady" => Self::Steady,
            "camera" => Self::Camera,
            "all" => Self::All,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Steady => "steady",
            Self::Camera => "camera",
            Self::All => "all",
        }
    }
    /// Builds pictures between two source pictures: these show one picture per refresh.
    pub fn between(self) -> bool {
        matches!(self, Self::Camera | Self::All)
    }
}

/// Where the renderer can consume an in-between picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Video,
    Canvas,
}

impl Target {
    pub fn for_image(
        setting: Mode,
        off: Option<&crate::stats::QualityOff>,
        supported: bool,
    ) -> Result<Self, &crate::stats::QualityOff> {
        match off {
            None => Ok(Self::Canvas),
            Some(crate::stats::QualityOff::Setting)
                if matches!(setting, Mode::Camera | Mode::Steady) && supported =>
            {
                Ok(Self::Video)
            }
            Some(reason) => Err(reason),
        }
    }
}

/// What a shown instant got; the profile's `kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Source,
    Interp,
    HoldCut,
    HoldDup,
    HoldGap,
    HoldOff,
    LatePair,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Interp => "interp",
            Self::HoldCut => "hold_cut",
            Self::HoldDup => "hold_dup",
            Self::HoldGap => "hold_gap",
            Self::HoldOff => "hold_off",
            Self::LatePair => "late_pair",
        }
    }
}

/// A standing camera's correction below this (source pixels) shows the real picture.
const SETTLED: f32 = 0.05;
/// Synthesis cost per source pixel measured in I2 (8.8 ms at 4K): kept under half a refresh by
/// building a new picture only every `stride` refreshes.
const SYNTH_NS_PER_PIXEL: f64 = 0.18;
/// Share of the refreshes a built picture stays on screen that its whole cost (synthesis, image
/// graph, network slice) may take.
const UP_SHARE: f64 = 0.95;
/// How long a shorter stride must keep fitting before it is taken: a cost near the edge changes
/// the rate of new pictures at most once a second, and never on one fast draw.
const HOLD_NS: u64 = 1_000_000_000;

struct EncodedDump {
    dir: PathBuf,
    step_ns: i64,
    min_ns: i64,
    last_bucket: Option<i64>,
    active_a_ns: Option<i64>,
    dumped_a_ns: Option<i64>,
}

impl EncodedDump {
    fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("RPV_INTERP_DUMP_ENCODED")?);
        let step_ms = std::env::var("RPV_INTERP_DUMP_STEP_MS")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&m| m > 0)
            .unwrap_or(1500);
        let min_ms = std::env::var("RPV_INTERP_DUMP_MIN_MS")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&m| m >= 0)
            .unwrap_or(1000);
        Some(Self {
            dir,
            step_ns: step_ms.saturating_mul(1_000_000),
            min_ns: min_ms.saturating_mul(1_000_000),
            last_bucket: None,
            active_a_ns: None,
            dumped_a_ns: None,
        })
    }

    fn want(&mut self, a_ns: i64, b_ns: i64, t_ns: i64) -> bool {
        if a_ns < self.min_ns || b_ns <= a_ns || self.dumped_a_ns == Some(a_ns) {
            return false;
        }
        let bucket = a_ns / self.step_ns;
        if self.active_a_ns != Some(a_ns) && self.last_bucket != Some(bucket) {
            self.last_bucket = Some(bucket);
            self.active_a_ns = Some(a_ns);
        }
        let mid_ns = a_ns + (b_ns - a_ns) / 2;
        if self.active_a_ns == Some(a_ns) && t_ns >= mid_ns {
            self.dumped_a_ns = Some(a_ns);
            return true;
        }
        false
    }
}

#[derive(Default)]
pub struct Interp {
    pub mode: Mode,
    /// `true` when `Mode::All` runs on the unified `RIFE-Canvas` engine.
    pub rife2x: bool,
    /// Unified `RIFE-Canvas` pair-synthesis mode (`Camera` or `All`) active.
    pub camera_rife: bool,
    /// Active engine run mode from `gpu.camera_rife_pre_draw`.
    pub run_mode: RifeRunMode,
    last_camera_rife: Option<(CameraRifeSynth, u64, (f32, [f32; 2]))>,
    last_camera_rife_debug_pair: Option<(u64, u64)>,
    /// The engine could not start on this device or failed, with its error; holds until the
    /// next file or source-size change.
    pub unavailable: Option<crate::stats::EngineReason>,
    path: CameraPath,
    /// Refreshes since a picture was built, while every one since showed a built picture.
    built_ago: Option<u64>,
    /// Device time of a draw that processed a new picture (see [`Interp::set_picture_cost`]).
    picture_ns: Option<u64>,
    /// Device time of synthesis + overlay/encode, when measured.
    synth_ns: Option<u64>,
    /// Device time of the network slice sent after each present.
    slice_ns: u64,
    stride: Stride,
    /// The fraction and camera shift of the last instant built (for the profile).
    pub last_step: (f32, [f32; 2]),
    /// The exact instant of the last picture built: its timestamp is rounded to the file's
    /// time base (a millisecond in Matroska).
    pub last_instant_ns: Option<i64>,
    /// Pictures in the one shown at the last instant built (1: no blend), for the profile.
    pub last_taps: u8,
    /// `RPV_INTERP_DEBUG`, read at start-up (see [`crate::interp_debug`]).
    debug: Option<crate::interp_debug::Debug>,
    /// Time a test-clock dump held this draw, for --duration and in-flight restoration.
    pub proof_pause: std::time::Duration,
    /// `RPV_INTERP_DUMP_ENCODED`: deterministic `2560x1440` encoded dumps at `alpha = 0.5`.
    encoded_dump: Option<EncodedDump>,
    /// Set for one refresh when `encoded_dump` triggers a capture `(a_ns, b_ns, global, shift, taps_a, taps_b)`.
    #[allow(clippy::type_complexity)]
    pub encoded_dump_tag: Option<(i64, i64, [f32; 2], [f32; 2], u8, u8)>,
    /// The camera lock's offset of the frame of the file drawn this refresh (source pixels), when
    /// the frame is drawn as decoded with the lock on; the scaler moves it.
    pub lock_shift: Option<[f32; 2]>,
    /// Last `(frame_id, quantized_shift)` counted as `Kind::Interp` in `Mode::Steady`, so
    /// repeated refreshes of the same shifted frame report `Kind::Source` instead of inflating
    /// `stats.invented_per_s` to monitor refresh rate.
    last_steady_counted: Option<(u64, [i32; 2])>,
    /// Frozen per-frame `Mode::Steady` shifts keyed by `(frame_id, pts_ns)` storing
    /// `(effective_shift, is_pan_shift)` so `store_ahead` and `try_submit_restore_finalize`
    /// match `poll_and_pick_steady_frame` bit-for-bit.
    frozen_steady_shifts: VecDeque<(u64, i64, [f32; 2], bool)>,
    /// Recent `CameraEst` pair reports for Etapa 2 pan-aligned oversample gating.
    recent_steady_pairs: VecDeque<RifeDetection>,
}

impl Interp {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            debug: crate::interp_debug::Debug::from_env(),
            encoded_dump: EncodedDump::from_env(),
            ..Self::default()
        }
    }
    /// What the information panel tells: nothing while off.
    pub fn label(&self, supported: bool) -> Option<crate::ui::Msg> {
        use crate::ui::Msg;
        match self.mode {
            Mode::Off => None,
            _ if self.unavailable.is_some() || !supported => Some(Msg::InterpUnavailable),
            Mode::Steady => Some(Msg::InterpLight),
            Mode::Camera => Some(Msg::InterpCamera),
            Mode::All => Some(Msg::InterpFull),
        }
    }
    /// Legacy CPU-side motion build flag (engine builds now live on `Gpu`).
    pub fn preparing(&self) -> bool {
        false
    }
    /// Legacy CPU-side motion build flag (engine builds now live on `Gpu`).
    pub fn building(&self) -> bool {
        false
    }
    /// No-op kept for shutdown lifecycle symmetry (`Gpu` owns engine build threads).
    pub fn signal_stop(&self) {}
    /// What a draw of a new picture costs on the device, the image graph included, and the
    /// network slice every refresh carries.
    pub fn set_picture_cost(
        &mut self,
        picture_ns: Option<u64>,
        synth_ns: Option<u64>,
        slice_ns: u64,
    ) {
        self.picture_ns = picture_ns;
        self.synth_ns = synth_ns;
        self.slice_ns = slice_ns;
    }
    /// Refreshes each built in-between picture stays on screen now (0 before the first).
    pub fn stride(&self) -> u64 {
        self.stride.current
    }
    /// True when the next refresh is due to synthesize a new `Stride >= 2` picture (so the
    /// current reuse refresh should slice `InstantHalf1` ahead).
    pub fn next_refresh_will_synth(&self) -> bool {
        self.stride.current >= 2 && self.built_ago.is_some_and(|n| n + 1 >= self.stride.current)
    }
    pub fn reset(&mut self) {
        self.path.reset();
        self.last_camera_rife = None;
        self.last_camera_rife_debug_pair = None;
        self.built_ago = None;
        self.stride.note_reset();
        self.encoded_dump_tag = None;
        self.lock_shift = None;
        self.last_steady_counted = None;
        self.frozen_steady_shifts.clear();
        self.recent_steady_pairs.clear();
    }
    /// Clears cached interpolation state on file close or device teardown.
    pub fn release(&mut self) {
        self.reset();
    }

    /// Feeds completed `Detect`-only reports from `SharedRife` into [`CameraPath`].
    pub fn ingest_rife_detections(&mut self, reports: &[RifeDetection]) {
        for r in reports {
            if self.path.is_empty() {
                self.path.push(r.a_ns, None);
            }
            if r.is_dup {
                self.path.push_repeat(r.b_ns, r.global_xy);
            } else if r.is_cut {
                self.path.push(r.b_ns, None);
            } else {
                self.path.push(r.b_ns, Some(r.global_xy));
            }
            self.recent_steady_pairs.push_back(*r);
            while self.recent_steady_pairs.len() > 32 {
                self.recent_steady_pairs.pop_front();
            }
        }
    }

    /// Returns the cached `CameraEst` detection for the exact frame pair `(a_id, b_id)`, if any.
    pub fn steady_pair_info(&self, a_id: u64, b_id: u64) -> Option<RifeDetection> {
        self.recent_steady_pairs
            .iter()
            .rev()
            .find(|r| r.a_id == a_id && r.b_id == b_id)
            .copied()
    }

    /// Freezes and returns the effective `Mode::Steady` shift for frame `(a_id, a_ns)` so
    /// prefetch and display always agree bit-for-bit.
    pub fn steady_shift_for_frame(&mut self, a_id: u64, a_ns: i64) -> [f32; 2] {
        self.steady_shift_entry(a_id, a_ns).0
    }

    fn steady_shift_entry(&mut self, a_id: u64, a_ns: i64) -> ([f32; 2], bool) {
        if let Some((_, _, shift, is_pan)) = self
            .frozen_steady_shifts
            .iter()
            .rev()
            .find(|&&(id, ns, _, _)| id == a_id && ns == a_ns)
        {
            return (*shift, *is_pan);
        }
        self.path.settle(a_ns);
        let raw = self.path.steady_shift(a_ns, true);
        let (shift, is_pan) = if raw[0].hypot(raw[1]) >= SETTLED {
            (raw, true)
        } else if crate::motion_path::lock_on() {
            let held_off = self.path.hold_offset(a_ns);
            if held_off[0].hypot(held_off[1]) >= SETTLED {
                (held_off, false)
            } else {
                ([0.0, 0.0], false)
            }
        } else {
            ([0.0, 0.0], false)
        };
        self.frozen_steady_shifts
            .push_back((a_id, a_ns, shift, is_pan));
        while self.frozen_steady_shifts.len() > 32 {
            self.frozen_steady_shifts.pop_front();
        }
        (shift, is_pan)
    }

    /// Updates [`Self::lock_shift`] from [`CameraPath`] without synthesizing a new frame.
    pub fn hold_lock_only(&mut self, media: &Playback) {
        self.lock_shift = None;
        if !crate::motion_path::lock_on() {
            return;
        }
        let Some(shown) = media.current.as_ref() else {
            return;
        };
        let ns = (seconds(shown.pts(), media.time_base) * 1e9).round() as i64;
        self.hold_lock_only_ns(ns);
    }

    pub fn hold_lock_only_ns(&mut self, ns: i64) {
        self.hold_lock_only_ns_with(ns, crate::motion_path::lock_on());
    }

    fn hold_lock_only_ns_with(&mut self, ns: i64, lock_on: bool) {
        self.lock_shift = if lock_on {
            Some(self.path.hold_offset(ns))
        } else {
            None
        };
    }

    /// Pre-draw phase for `Mode::Steady`: shifts frame `A` onto the even camera path via the
    /// single scaler (`self.lock_shift`) without `SharedRife` or a post-scale resample.
    /// Reports `Kind::Interp` only on the first refresh of a newly shifted source frame.
    pub fn poll_and_pick_steady(
        &mut self,
        media: &Playback,
        _t: f64,
        _interval_ns: u64,
        held: bool,
    ) -> (Option<CameraRifeSynth>, Kind) {
        self.proof_pause = std::time::Duration::ZERO;
        self.last_taps = 1;
        self.encoded_dump_tag = None;
        self.lock_shift = None;
        if held {
            return (None, Kind::HoldOff);
        }
        let Some(frame_a) = media.current.as_ref() else {
            return (None, Kind::HoldGap);
        };
        let a_ns = (seconds(frame_a.pts(), media.time_base) * 1e9).round() as i64;
        self.poll_and_pick_steady_frame(frame_a.identity(), a_ns, false)
    }

    fn poll_and_pick_steady_frame(
        &mut self,
        a_id: u64,
        a_ns: i64,
        held: bool,
    ) -> (Option<CameraRifeSynth>, Kind) {
        self.proof_pause = std::time::Duration::ZERO;
        self.last_taps = 1;
        self.encoded_dump_tag = None;
        self.lock_shift = None;
        if held {
            return (None, Kind::HoldOff);
        }
        let (shift, is_pan_shift) = self.steady_shift_entry(a_id, a_ns);
        self.last_instant_ns = Some(a_ns);
        self.lock_shift = (shift != [0.0, 0.0]).then_some(shift);
        if !is_pan_shift {
            self.last_step = (0.0, [0.0, 0.0]);
            return (None, Kind::Source);
        }
        self.last_step = (0.0, shift);
        let key = (
            a_id,
            [
                (shift[0] * 1024.0).round() as i32,
                (shift[1] * 1024.0).round() as i32,
            ],
        );
        let kind = if self.last_steady_counted == Some(key) {
            Kind::Source
        } else {
            self.last_steady_counted = Some(key);
            Kind::Interp
        };
        (None, kind)
    }

    pub fn set_camera_rife_half1_ns(&mut self, half1_ns: u64) {
        self.stride.sliced_half1_est_ns = half1_ns;
    }

    /// Returns `true` when the next `CameraRife` refresh will reuse the previous synthesized frame
    /// instead of synthesizing a new one (so pre-draw must not block on an in-flight pair slice).
    pub fn will_reuse_camera_rife(
        &self,
        pair_a: u64,
        rep_ready: bool,
        admitted: bool,
        is_cut: bool,
        is_dup: bool,
    ) -> bool {
        let next_built_ago = self.built_ago.map(|n| n + 1);
        camera_rife_try_reuse(
            self.last_camera_rife.as_ref(),
            pair_a,
            next_built_ago,
            self.stride.current.max(1),
            is_cut,
            is_dup,
            rep_ready,
            admitted,
        )
        .is_some()
    }

    /// Pre-draw phase for unified `RIFE-Canvas` (`Camera` and `All`). Uses linear `t` and runs
    /// the cold-GPU-guarded adaptive stride ladder.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_and_pick_camera_rife(
        &mut self,
        media: &Playback,
        t: f64,
        interval_ns: u64,
        held: bool,
        input: CameraRifeInput,
    ) -> (Option<CameraRifeSynth>, Kind) {
        self.proof_pause = std::time::Duration::ZERO;
        self.last_taps = 1;
        self.encoded_dump_tag = None;
        self.lock_shift = None;
        if held {
            let _ = self.built_ago.take();
            self.stride.note_hold(interval_ns);
            return (None, Kind::HoldOff);
        }
        let Some(frame_a) = media.current.as_ref() else {
            let _ = self.built_ago.take();
            return (None, Kind::HoldGap);
        };
        let Some(frame_b) = media.upcoming().next() else {
            let _ = self.built_ago.take();
            return (None, Kind::HoldGap);
        };
        let to_ns = |f: &Frame| (seconds(f.pts(), media.time_base) * 1e9).round() as i64;
        let (a_ns, b_ns) = input
            .span
            .unwrap_or_else(|| (to_ns(frame_a), to_ns(frame_b)));
        self.poll_and_pick_camera_rife_pair(
            a_ns,
            b_ns,
            (frame_a.identity(), frame_b.identity()),
            frame_a.width(),
            frame_a.height(),
            media.time_base,
            t,
            interval_ns,
            false,
            input,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_and_pick_camera_rife_pair(
        &mut self,
        a_ns: i64,
        b_ns: i64,
        pair_ids: (u64, u64),
        width: u32,
        height: u32,
        time_base: rpv_core::Rational,
        t: f64,
        interval_ns: u64,
        held: bool,
        input: CameraRifeInput,
    ) -> (Option<CameraRifeSynth>, Kind) {
        self.proof_pause = std::time::Duration::ZERO;
        self.last_taps = 1;
        self.encoded_dump_tag = None;
        self.lock_shift = None;
        let built_ago = self.built_ago.take().map(|n| n + 1);
        if held {
            self.stride.note_hold(interval_ns);
            return (None, Kind::HoldOff);
        }
        let t_ns = (t * 1e9).round() as i64;
        let pair = input.pan_pair.unwrap_or(pair_ids);
        let pixels = f64::from(width) * f64::from(height);
        let min_floor = if input.no_coop || (pixels > 1920.0 * 1080.0 && interval_ns <= 10_000_000)
        {
            2
        } else {
            1
        };
        let eff_synth_ns = self.synth_ns.map(|s| {
            if self.stride.current >= 2 && input.last_was_sliced {
                let half1 = if self.stride.sliced_half1_est_ns > 0 {
                    self.stride.sliced_half1_est_ns
                } else {
                    400_000
                };
                s.saturating_add(half1)
            } else {
                s
            }
        });
        let fits = stride(
            pixels,
            self.picture_ns,
            eff_synth_ns,
            self.slice_ns,
            interval_ns,
        );
        let cur_stride = self.stride.next_camera_rife(fits, min_floor, interval_ns);
        let debug_pair = input
            .pan_pair
            .map(|p| (input.canon_pair_a.unwrap_or(p.0), p.1));
        if let Some(d) = self.debug.as_mut()
            && let Some(debug_pair) = debug_pair
            && input.rep_ready
            && self.last_camera_rife_debug_pair != Some(debug_pair)
        {
            self.last_camera_rife_debug_pair = Some(debug_pair);
            let verdict = if input.is_cut {
                "Cut"
            } else if input.is_dup {
                "Duplicate"
            } else if input.is_pan {
                "Motion"
            } else {
                "Hold"
            };
            d.pair_camera_rife(
                b_ns,
                verdict,
                input.h_cam_xy[0],
                input.h_cam_xy[1],
                input.is_pan,
                input.run,
                input.m_cam,
                input.sigma_bg,
                cur_stride as u8,
            );
        }
        let admitted = if input.all_motion {
            !input.is_cut && !input.is_dup
        } else {
            input.is_pan
        };
        let canon_a = input.canon_pair_a.unwrap_or(pair.0);
        if let Some((cs, step)) = camera_rife_try_reuse(
            self.last_camera_rife.as_ref(),
            canon_a,
            built_ago,
            cur_stride,
            input.is_cut,
            input.is_dup,
            input.rep_ready,
            admitted,
        ) {
            self.built_ago = built_ago;
            self.last_step = step;
            self.last_instant_ns = Some(t_ns);
            return (Some(cs), Kind::Interp);
        }
        // The pair's features are gone (a refresh landed just short of the predicted switch): keep
        // its last picture, since A itself would jump the pan back.
        if !input.is_cut
            && !input.is_dup
            && !input.pair_ready
            && let Some((cs, _, step)) = self.last_camera_rife.as_ref()
            && cs.pair.1 == pair_ids.1
            && built_ago.is_some_and(|n| n <= cur_stride + 1)
        {
            let (cs, step) = (cs.clone(), *step);
            self.built_ago = built_ago;
            self.last_step = step;
            self.last_instant_ns = Some(t_ns);
            return (Some(cs), Kind::Interp);
        }
        if input.is_cut {
            return (None, Kind::HoldCut);
        }
        if input.is_dup {
            return (None, Kind::HoldDup);
        }
        if !admitted {
            return (None, Kind::Source);
        }
        if !input.pair_ready {
            return (None, Kind::LatePair);
        }
        let t_frac = ((t_ns - a_ns) as f64 / (b_ns - a_ns).max(1) as f64)
            .clamp(1.0 / 128.0, 127.0 / 128.0) as f32;
        let pts = ((a_ns + ((b_ns - a_ns) as f64 * f64::from(t_frac)).round() as i64) as f64 / 1e9
            * (time_base.den as f64 / time_base.num.max(1) as f64))
            .round() as i64;
        if let Some(enc) = self.encoded_dump.as_mut()
            && enc.want(a_ns, b_ns, t_ns)
        {
            self.encoded_dump_tag = Some((a_ns, b_ns, input.h_cam_xy, [0.0, 0.0], 1, 1));
        }
        let cs = CameraRifeSynth {
            id: rpv_core::next_picture_id(),
            pts,
            pair,
            t: t_frac,
            stride: cur_stride.min(255) as u8,
            is_pan: input.is_pan,
            run: input.run,
        };
        let step = (t_frac, [0.0, 0.0]);
        self.stride.note_heavy_gpu(std::time::Instant::now());
        self.last_camera_rife = Some((cs.clone(), canon_a, step));
        self.built_ago = Some(0);
        self.last_step = step;
        self.last_instant_ns = Some(t_ns);
        (Some(cs), Kind::Interp)
    }

    pub fn encoded_dump_dir(&self) -> Option<&std::path::Path> {
        self.encoded_dump.as_ref().map(|d| d.dir.as_path())
    }

    pub fn built_ago(&self) -> Option<u64> {
        self.built_ago
    }

    pub fn want_camera_rife_dump(&mut self, a_ns: i64, b_ns: i64) -> bool {
        self.debug.as_mut().is_some_and(|d| d.wants(a_ns, b_ns))
    }

    pub fn debug_mut(&mut self) -> Option<&mut crate::interp_debug::Debug> {
        self.debug.as_mut()
    }
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AheadPick {
    Pic { index: usize, use_shown: bool },
    Upcoming(usize),
}

#[cfg(test)]
pub(crate) fn chain_from(
    raws: &[u64],
    next: Option<u64>,
    own: bool,
    camera: bool,
    held: bool,
    saved_ids: [Option<u64>; 2],
) -> Option<usize> {
    if !own {
        return Some(0);
    }
    let next = next?;
    match raws.iter().position(|&r| r == next) {
        Some(i @ (1 | 2)) if camera => Some(i - 1),
        _ => (!held && saved_ids.contains(&Some(next))).then_some(0),
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_ahead_target(
    pics: &[(i64, u64, Option<u64>, bool)],
    upcoming_after_b: Option<(usize, i64)>,
    (at, own): (usize, bool),
    camera: bool,
    t_ns: i64,
    interval_ns: u64,
    slices: usize,
    saved_ids: [Option<u64>; 2],
    tracked_id: Option<u64>,
) -> Option<AheadPick> {
    let is_saved = |raw_id: u64, shown_id: Option<u64>| {
        saved_ids.contains(&Some(raw_id)) || shown_id.is_some_and(|s| saved_ids.contains(&Some(s)))
    };
    let pick_pic = |index: usize, raw_id: u64, shown_id: Option<u64>| {
        let use_shown = camera
            && shown_id.is_some()
            && if own {
                tracked_id == shown_id
            } else {
                tracked_id != Some(raw_id)
            };
        AheadPick::Pic { index, use_shown }
    };
    let (b, c) = (at + 1, at + 2);
    if let Some(&(_, raw_id, shown_id, _)) = pics.get(b)
        && !is_saved(raw_id, shown_id)
    {
        return Some(pick_pic(b, raw_id, shown_id));
    }
    let b_ns = pics.get(b).map_or(t_ns, |b| b.0);
    let deadline_ns = ((slices as u64 + 1).saturating_mul(interval_ns.max(1))) as i64;
    let due = b_ns - t_ns <= deadline_ns;
    if let Some(&(_, raw_id, shown_id, tried)) = pics.get(c) {
        if is_saved(raw_id, shown_id) {
            return None;
        }
        if !camera || own || tried || tracked_id == Some(raw_id) {
            return Some(pick_pic(c, raw_id, shown_id));
        }
        if due {
            return Some(AheadPick::Pic {
                index: c,
                use_shown: false,
            });
        }
        return None;
    }
    if pics.len() == c && due {
        return upcoming_after_b.map(|(idx, _)| AheadPick::Upcoming(idx));
    }
    None
}

/// Returns the cached `CameraRifeSynth` when a reuse refresh keeps it on screen
/// (including after `SharedRife` has already handed over to the next pair), while
/// still blocking reuse on cuts, duplicates, and confirmed non-admitted new pairs.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn camera_rife_try_reuse(
    last: Option<&(CameraRifeSynth, u64, (f32, [f32; 2]))>,
    pair_a: u64,
    built_ago: Option<u64>,
    cur_stride: u64,
    is_cut: bool,
    is_dup: bool,
    rep_ready: bool,
    admitted: bool,
) -> Option<(CameraRifeSynth, (f32, [f32; 2]))> {
    if is_cut || is_dup {
        return None;
    }
    let (last_cs, last_pair, step) = last?;
    let same_pair = *last_pair == pair_a;
    if same_pair && reuses(Mode::Camera, true, built_ago, cur_stride) {
        return Some((last_cs.clone(), *step));
    }
    if !same_pair && (!rep_ready || admitted) && reuses(Mode::Camera, false, built_ago, cur_stride)
    {
        return Some((last_cs.clone(), *step));
    }
    None
}

/// Refreshes each built picture must stay on screen: the synthesis, the draw of the new picture
/// (`picture_ns`, the image graph) and the network slice each of those refreshes sends
/// (`slice_ns`) fit together in [`UP_SHARE`] of them, all on the same card.
fn stride(
    pixels: f64,
    picture_ns: Option<u64>,
    synth_ns: Option<u64>,
    slice_ns: u64,
    interval_ns: u64,
) -> u64 {
    let refresh = interval_ns as f64;
    let room = (UP_SHARE * refresh - slice_ns as f64).max(0.1 * refresh);
    if let Some(measured) = synth_ns {
        return ((measured as f64 / room).ceil() as u64).max(1);
    }
    let synth = pixels * SYNTH_NS_PER_PIXEL;
    let Some(draw) = picture_ns else {
        return ((synth / (0.5 * refresh)).ceil() as u64).max(1);
    };
    (((synth + draw as f64) / room).ceil() as u64).max(1)
}

/// Idle GPU interval after which modern GPUs may drop to low power clocks (~250-300 ms).
const COLD_GPU_IDLE_NS: u64 = 300_000_000;

/// Refreshes each built picture stays on screen (0 before the first).
#[derive(Default)]
struct Stride {
    current: u64,
    /// How long a shorter stride has fitted without a break.
    shorter_ns: u64,
    /// Cold-GPU / post-pause floor (`>= 2` for `500 ms`).
    floor: u64,
    floor_ns: u64,
    paused_held_ns: u64,
    sliced_half1_est_ns: u64,
    last_heavy_gpu_at: Option<std::time::Instant>,
}

impl Stride {
    fn note_reset(&mut self) {
        self.floor = self.floor.max(2);
        self.floor_ns = 500_000_000;
        self.paused_held_ns = 0;
        self.last_heavy_gpu_at = None;
    }

    fn note_idle_gap(&mut self, gap_ns: u64) {
        if gap_ns >= COLD_GPU_IDLE_NS {
            self.floor = self.floor.max(2);
            self.floor_ns = 500_000_000;
        }
    }

    fn note_hold(&mut self, interval_ns: u64) {
        self.paused_held_ns = self.paused_held_ns.saturating_add(interval_ns);
        if self.paused_held_ns >= COLD_GPU_IDLE_NS {
            self.floor = self.floor.max(2);
            self.floor_ns = 500_000_000;
        }
    }

    fn note_heavy_gpu(&mut self, now: std::time::Instant) {
        self.last_heavy_gpu_at = Some(now);
    }

    fn next_camera_rife(&mut self, fits: u64, min_floor: u64, interval_ns: u64) -> u64 {
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_heavy_gpu_at {
            let gap_ns = now
                .saturating_duration_since(prev)
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            self.note_idle_gap(gap_ns);
        }
        self.paused_held_ns = 0;
        if self.floor_ns > 0 {
            self.floor_ns = self.floor_ns.saturating_sub(interval_ns);
            if self.floor_ns == 0 {
                self.floor = 1;
            }
        }
        let target_floor = self.floor.max(min_floor);
        self.next(fits.max(target_floor), interval_ns)
    }

    /// This refresh's stride, given the one that fits now: a longer one at once, a shorter one
    /// once it has fitted for [`HOLD_NS`].
    fn next(&mut self, fits: u64, interval_ns: u64) -> u64 {
        if fits >= self.current {
            self.shorter_ns = 0;
            self.current = fits;
        } else {
            self.shorter_ns += interval_ns;
            if self.shorter_ns >= HOLD_NS {
                self.shorter_ns = 0;
                self.current = fits;
            }
        }
        self.current
    }
}

/// Whether a refresh shows the last built picture again: build every `stride` refreshes, across
/// a change of pair too, never after a refresh that showed something else.
fn reuses(_mode: Mode, _same_pair: bool, built_ago: Option<u64>, stride: u64) -> bool {
    built_ago.is_some_and(|n| n < stride)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: i64 = 41_708_333;

    #[test]
    fn pictures_the_card_cannot_draw_per_refresh_are_built_every_other_one() {
        let refresh = 6_060_606;
        let pixels = 1280.0 * 720.0;
        assert_eq!(stride(pixels, None, None, 0, refresh), 1);
        assert_eq!(stride(pixels, Some(2_000_000), None, 0, refresh), 1);
        let s = stride(pixels, Some(8_800_000), None, 0, refresh);
        assert_eq!(s, 2);
        assert_eq!(stride(pixels, Some(4_000_000), None, 0, refresh), 1);
        assert_eq!(stride(pixels, Some(4_000_000), None, 1_000_000, refresh), 1);
        assert_eq!(stride(pixels, Some(4_000_000), None, 1_700_000, refresh), 2);
        let hd = 1920.0 * 1080.0;
        assert_eq!(stride(hd, Some(21_000_000), None, 0, refresh), 4);
        assert_eq!(stride(hd, Some(21_000_000), None, 2_000_000, refresh), 6);
        assert_eq!(
            stride(hd, Some(200_000), Some(18_000_000), 0, 16_666_667),
            2
        );
        let mut ago = None;
        let mut built = vec![];
        for (k, shown) in [true, true, true, true, true, false, true, true]
            .into_iter()
            .enumerate()
        {
            let next = ago.map(|n: u64| n + 1);
            if !shown {
                ago = None;
                continue;
            }
            let same_pair = k < 3;
            if k > 0 && reuses(Mode::Camera, same_pair, next, s) {
                ago = next;
            } else {
                built.push(k);
                ago = Some(0);
            }
        }
        assert_eq!(built, [0, 2, 4, 6]);
        let (mut st, ms10) = (Stride::default(), 10_000_000);
        assert_eq!(st.next(3, ms10), 3);
        for _ in 0..50 {
            assert_eq!(st.next(2, ms10), 3);
        }
        for _ in 0..50 {
            st.next(2, ms10);
        }
        assert_eq!(st.current, 2);
    }

    #[test]
    fn camera_rife_cold_gpu_guard_and_floor() {
        let ms10 = 10_000_000;
        let mut st = Stride::default();
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
        // Pause < 300 ms keeps stride 1.
        for _ in 0..20 {
            st.note_hold(ms10);
        }
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
        // Pause >= 300 ms triggers cold-GPU floor >= 2 for 500 ms.
        for _ in 0..30 {
            st.note_hold(ms10);
        }
        assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        // Still holding floor >= 2 during the 500 ms window.
        for _ in 0..48 {
            assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        }
        // After floor expires, must still fit HOLD_NS (1.0 s) before dropping to 1.
        assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        for _ in 0..100 {
            st.next_camera_rife(1, 1, ms10);
        }
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
        // Non-coop floor keeps Stride >= 2 permanently.
        assert_eq!(st.next_camera_rife(1, 2, ms10), 2);
    }

    #[test]
    fn camera_rife_idle_gap_raises_cold_gpu_floor() {
        let mut st = Stride::default();
        let interval = 6_060_606;
        assert_eq!(st.next_camera_rife(1, 1, interval), 1);
        st.note_idle_gap(COLD_GPU_IDLE_NS);
        assert_eq!(st.next_camera_rife(1, 1, interval), 2);
    }

    #[test]
    fn camera_rife_stride_non_oscillating_when_sliced() {
        let refresh = 6_060_606;
        let hd = 1920.0 * 1080.0;
        // Unsliced synth (2.4 ms) fits in room = 0.95*6.06 - 2.6 = 3.16 ms -> stride 1.
        // Sliced eff_synth (2.4 ms half2 + 1.0 ms half1 floor = 3.4 ms) exceeds room 3.16 ms -> stride 2.
        let slice_ns = 2_600_000;
        let s_unsliced = stride(hd, Some(3_000_000), Some(2_400_000), slice_ns, refresh);
        let s_sliced = stride(
            hd,
            Some(3_000_000),
            Some(2_400_000 + 1_000_000),
            slice_ns,
            refresh,
        );
        assert_eq!(s_unsliced, 1);
        assert!(
            s_sliced >= 2,
            "expected sliced eff_synth estimate to hold stride >= 2, got {s_sliced}"
        );
    }

    #[test]
    fn camera_rife_next_refresh_will_synth_matches_stride_2() {
        let mut interp = Interp::new(Mode::Camera);
        interp.camera_rife = true;
        interp.stride.current = 2;
        interp.built_ago = Some(0);
        assert!(!interp.next_refresh_will_synth());
        interp.built_ago = Some(1);
        assert!(interp.next_refresh_will_synth());
        interp.stride.current = 1;
        interp.built_ago = Some(1);
        assert!(!interp.next_refresh_will_synth());
    }

    #[test]
    fn camera_rife_reuses_after_handover_when_not_cut() {
        let cs = CameraRifeSynth {
            id: 42,
            pts: 100,
            pair: (1, 2),
            t: 0.5,
            stride: 2,
            is_pan: true,
            run: 3,
        };
        let last = Some((cs, 1, (0.5, [0.0, 0.0])));
        assert!(
            camera_rife_try_reuse(last.as_ref(), 2, Some(1), 2, false, false, false, false)
                .is_some()
        );
        assert!(
            camera_rife_try_reuse(last.as_ref(), 2, Some(1), 2, false, false, true, false)
                .is_none()
        );
        assert!(
            camera_rife_try_reuse(last.as_ref(), 2, Some(1), 2, false, false, true, true).is_some()
        );
        assert!(
            camera_rife_try_reuse(last.as_ref(), 1, Some(1), 2, true, false, true, true).is_none()
        );
        assert!(
            camera_rife_try_reuse(last.as_ref(), 1, Some(1), 2, false, true, true, true).is_none()
        );
    }

    #[test]
    fn cpu_luma_thumb_duplicate_detection() {
        let a = [100u16; 1024];
        let mut b = [100u16; 1024];
        assert!(cpu_frames_duplicate(&a, &b));
        b[0] = 109;
        assert!(!cpu_frames_duplicate(&a, &b));
        b[0] = 100;
        for v in b.iter_mut() {
            *v = 102;
        }
        assert!(!cpu_frames_duplicate(&a, &b));
    }

    #[test]
    fn target_for_image_allows_camera_on_original() {
        use crate::stats::QualityOff;
        assert_eq!(
            Target::for_image(Mode::Camera, None, true),
            Ok(Target::Canvas)
        );
        assert_eq!(
            Target::for_image(Mode::Camera, Some(&QualityOff::Setting), true),
            Ok(Target::Video)
        );
        assert_eq!(
            Target::for_image(Mode::Steady, Some(&QualityOff::Setting), true),
            Ok(Target::Video)
        );
        assert_eq!(
            Target::for_image(Mode::Steady, Some(&QualityOff::Setting), false),
            Err(&QualityOff::Setting)
        );
        assert_eq!(
            Target::for_image(Mode::All, Some(&QualityOff::Setting), true),
            Err(&QualityOff::Setting)
        );
        assert_eq!(
            Target::for_image(Mode::Camera, Some(&QualityOff::Setting), false),
            Err(&QualityOff::Setting)
        );
    }

    #[test]
    fn modes_parse() {
        for mode in [Mode::Off, Mode::Steady, Mode::Camera, Mode::All] {
            assert_eq!(Mode::parse(mode.name()), Some(mode));
        }
        assert_eq!(Mode::parse("invalid"), None);
    }

    #[test]
    fn will_reuse_camera_rife_matches_reuse_contract() {
        let mut interp = Interp::new(Mode::Camera);
        let cs = CameraRifeSynth {
            id: 99,
            pts: 1000,
            pair: (10, 20),
            t: 0.5,
            stride: 2,
            is_pan: true,
            run: 3,
        };
        interp.last_camera_rife = Some((cs, 10, (0.5, [0.0, 0.0])));
        interp.built_ago = Some(0);
        interp.stride.current = 2;
        assert!(interp.will_reuse_camera_rife(10, true, true, false, false));
        assert!(interp.will_reuse_camera_rife(20, false, false, false, false));
        assert!(!interp.will_reuse_camera_rife(20, true, false, false, false));
        assert!(!interp.will_reuse_camera_rife(10, true, true, true, false));
        assert!(!interp.will_reuse_camera_rife(10, true, true, false, true));
        interp.stride.current = 1;
        assert!(!interp.will_reuse_camera_rife(10, true, true, false, false));
    }

    #[test]
    fn camera_rife_dup_hold_and_24fps_boundary_t_frac_are_monotonic() {
        let frame_ns = 41_708_333i64;
        let refresh_ns = 6_011_422u64;
        let tb = rpv_core::Rational {
            num: 1,
            den: 1_000_000,
        };
        let base_input = |pair: (u64, u64)| CameraRifeInput {
            pan_pair: Some(pair),
            is_pan: true,
            is_dup: false,
            is_cut: false,
            run: 3,
            m_cam: 6.0,
            sigma_bg: 0.5,
            h_cam_xy: [6.0, 0.0],
            rep_ready: true,
            no_coop: false,
            last_was_sliced: false,
            pair_ready: true,
            span: None,
            canon_pair_a: Some(pair.0),
            all_motion: false,
        };

        let mut interp = Interp::new(Mode::Camera);
        let mut last_cont_ms = 0.0f64;
        let mut last_pts = -1i64;
        let mut last_idx = -1i64;
        let mut last_t_in_pair = 0.0f32;
        let mut t_ns = 0i64;
        let ideal = refresh_ns as f64 / 1e6;

        for i in 0..75 {
            let idx = t_ns / frame_ns;
            let a_ns = idx * frame_ns;
            let b_ns = (idx + 1) * frame_ns;
            let pair = (100 + idx as u64, 101 + idx as u64);
            let (cs_opt, kind) = interp.poll_and_pick_camera_rife_pair(
                a_ns,
                b_ns,
                pair,
                1920,
                1080,
                tb,
                t_ns as f64 / 1e9,
                refresh_ns,
                false,
                base_input(pair),
            );
            assert_eq!(kind, Kind::Interp, "refresh {i}");
            let cs = cs_opt.expect("CameraRifeSynth");
            assert!(
                cs.pts > last_pts,
                "refresh {i}: pts {} <= {}",
                cs.pts,
                last_pts
            );
            if idx == last_idx {
                assert!(
                    cs.t > last_t_in_pair,
                    "refresh {i}: t {} <= {}",
                    cs.t,
                    last_t_in_pair
                );
            }
            let cont_ms = (a_ns as f64 + f64::from(cs.t) * (b_ns - a_ns) as f64) / 1e6;
            if i > 0 {
                let step_ms = cont_ms - last_cont_ms;
                assert!(
                    step_ms > 0.0 && (step_ms - ideal).abs() < 0.75,
                    "step {i}: {step_ms:.3} ms diverges from ideal {ideal:.3} ms"
                );
            }
            last_cont_ms = cont_ms;
            last_pts = cs.pts;
            last_idx = idx;
            last_t_in_pair = cs.t;
            t_ns += refresh_ns as i64;
        }

        let p = (500, 501);
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0,
            frame_ns,
            p,
            1920,
            1080,
            tb,
            0.01,
            refresh_ns,
            true,
            base_input(p),
        );
        assert!(o.is_none() && k == Kind::HoldOff);

        let mut cut = base_input(p);
        cut.is_cut = true;
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0, frame_ns, p, 1920, 1080, tb, 0.01, refresh_ns, false, cut,
        );
        assert!(o.is_none() && k == Kind::HoldCut);

        let mut dup = base_input(p);
        dup.is_dup = true;
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0, frame_ns, p, 1920, 1080, tb, 0.01, refresh_ns, false, dup,
        );
        assert!(o.is_none() && k == Kind::HoldDup);

        let mut hold = base_input(p);
        hold.is_pan = false;
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0, frame_ns, p, 1920, 1080, tb, 0.01, refresh_ns, false, hold,
        );
        assert!(o.is_none() && k == Kind::Source);

        let mut late = base_input(p);
        late.pair_ready = false;
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0, frame_ns, p, 1920, 1080, tb, 0.01, refresh_ns, false, late,
        );
        assert!(o.is_none() && k == Kind::LatePair);

        // A pair already on screen whose features were taken keeps its picture; another pair's
        // picture never stands in for it.
        let q = (501, 502);
        let mut pick = |pair_ready| {
            let mut input = base_input(q);
            input.pair_ready = pair_ready;
            interp.poll_and_pick_camera_rife_pair(
                0, frame_ns, q, 1920, 1080, tb, 0.03, refresh_ns, false, input,
            )
        };
        let shown = pick(true).0.expect("synth").id;
        let (o, k) = pick(false);
        assert!(k == Kind::Interp && o.is_some_and(|cs| cs.id == shown));
        let next = (502, 503);
        let mut late = base_input(next);
        late.pair_ready = false;
        let (o, k) = interp.poll_and_pick_camera_rife_pair(
            0, frame_ns, next, 1920, 1080, tb, 0.036, refresh_ns, false, late,
        );
        assert!(o.is_none() && k == Kind::LatePair);

        let mut s2 = Interp::new(Mode::Camera);
        let mut s2_in = base_input((900, 901));
        s2_in.no_coop = true;
        let (f1, k1) = s2.poll_and_pick_camera_rife_pair(
            0,
            frame_ns,
            (900, 901),
            1920,
            1080,
            tb,
            0.006,
            refresh_ns,
            false,
            s2_in,
        );
        let f1 = f1.expect("first stride-2 synth");
        assert_eq!(k1, Kind::Interp);
        assert_eq!(f1.stride, 2);

        let (f2, k2) = s2.poll_and_pick_camera_rife_pair(
            0,
            frame_ns,
            (900, 901),
            1920,
            1080,
            tb,
            0.012,
            refresh_ns,
            false,
            s2_in,
        );
        let f2 = f2.expect("reused stride-2 synth");
        assert_eq!(k2, Kind::Interp);
        assert_eq!(f2.id, f1.id);

        let (f3, k3) = s2.poll_and_pick_camera_rife_pair(
            0,
            frame_ns,
            (900, 901),
            1920,
            1080,
            tb,
            0.018,
            refresh_ns,
            false,
            s2_in,
        );
        let f3 = f3.expect("rebuilt stride-2 synth");
        assert_eq!(k3, Kind::Interp);
        assert_ne!(f3.id, f1.id);
    }

    #[test]
    fn all_motion_admits_non_pan_pairs_and_blocks_cuts_and_dups() {
        let tb = rpv_core::Rational {
            num: 1,
            den: 1_000_000,
        };
        let mut interp = Interp::new(Mode::All);
        let mut input = CameraRifeInput {
            pan_pair: Some((10, 11)),
            is_pan: false,
            is_dup: false,
            is_cut: false,
            rep_ready: true,
            pair_ready: true,
            all_motion: true,
            ..Default::default()
        };
        let (cs, kind) = interp.poll_and_pick_camera_rife_pair(
            0,
            STEP,
            (10, 11),
            1280,
            720,
            tb,
            0.02,
            6_060_606,
            false,
            input,
        );
        assert_eq!(kind, Kind::Interp);
        let cs = cs.unwrap();
        assert!(!cs.is_pan);

        input.is_cut = true;
        let (cs, kind) = interp.poll_and_pick_camera_rife_pair(
            0,
            STEP,
            (10, 11),
            1280,
            720,
            tb,
            0.02,
            6_060_606,
            false,
            input,
        );
        assert!(cs.is_none() && kind == Kind::HoldCut);

        input.is_cut = false;
        input.is_dup = true;
        let (cs, kind) = interp.poll_and_pick_camera_rife_pair(
            0,
            STEP,
            (10, 11),
            1280,
            720,
            tb,
            0.02,
            6_060_606,
            false,
            input,
        );
        assert!(cs.is_none() && kind == Kind::HoldDup);
    }

    #[test]
    fn ingest_rife_detections_and_poll_and_pick_steady_reuse_same_frame_id() {
        let mut interp = Interp::new(Mode::Steady);
        let reports = [
            RifeDetection {
                a_id: 1,
                b_id: 2,
                a_ns: 0,
                b_ns: STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 2,
                b_id: 3,
                a_ns: STEP,
                b_ns: 2 * STEP,
                global_xy: [12.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 3,
                b_id: 4,
                a_ns: 2 * STEP,
                b_ns: 3 * STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: true,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 4,
                b_id: 5,
                a_ns: 3 * STEP,
                b_ns: 4 * STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 5,
                b_id: 6,
                a_ns: 4 * STEP,
                b_ns: 5 * STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 6,
                b_id: 7,
                a_ns: 5 * STEP,
                b_ns: 6 * STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
            RifeDetection {
                a_id: 7,
                b_id: 8,
                a_ns: 6 * STEP,
                b_ns: 7 * STEP,
                global_xy: [4.0, 0.0],
                is_cut: false,
                is_dup: false,
                follow: 0,
                still: 0,
            },
        ];
        interp.ingest_rife_detections(&reports);
        let (cs1, k1) = interp.poll_and_pick_steady_frame(77, STEP, false);
        let shift1 = interp.lock_shift;
        let (cs2, k2) = interp.poll_and_pick_steady_frame(77, STEP, false);
        assert!(
            cs1.is_none() && cs2.is_none(),
            "steady must not synthesize via RIFE"
        );
        assert!(shift1.is_some(), "expected single-scaler lock_shift");
        assert_eq!(interp.lock_shift, shift1);
        assert_eq!(
            k1,
            Kind::Interp,
            "first refresh of shifted frame counts as Interp"
        );
        assert_eq!(
            k2,
            Kind::Source,
            "repeated refresh must not inflate invented_per_s"
        );
        // Duplicate frame on 2s keeps non-zero shift without snapping to zero.
        let (cs_dup, _k_dup) = interp.poll_and_pick_steady_frame(78, 3 * STEP, false);
        assert!(cs_dup.is_none());
        assert!(
            interp.lock_shift.is_some_and(|s| s[0].abs() > 0.05),
            "2s repeat must keep shifted position, got {:?}",
            interp.lock_shift
        );
    }

    #[test]
    fn hold_lock_only_sets_and_clears_lock_shift() {
        let mut interp = Interp::new(Mode::Off);
        interp.hold_lock_only_ns_with(0, false);
        assert!(interp.lock_shift.is_none());
        interp.ingest_rife_detections(&[RifeDetection {
            a_id: 1,
            b_id: 2,
            a_ns: 0,
            b_ns: STEP,
            global_xy: [2.0, 0.0],
            is_cut: false,
            is_dup: false,
            follow: 0,
            still: 0,
        }]);
        interp.hold_lock_only_ns_with(0, true);
        assert!(interp.lock_shift.is_some());
        interp.hold_lock_only_ns_with(0, false);
        assert!(interp.lock_shift.is_none());
    }

    #[test]
    fn ahead_target_waits_for_camera_blend_then_falls_back_before_deadline() {
        let interval = 6_060_606;
        let pics = vec![
            (0, 10, Some(110), true),
            (STEP, 11, Some(111), true),
            (2 * STEP, 12, None, false),
        ];
        assert_eq!(
            pick_ahead_target(
                &pics,
                None,
                (0, false),
                true,
                STEP - 18_000_000,
                interval,
                2,
                [Some(110), Some(111)],
                None
            ),
            Some(AheadPick::Pic {
                index: 2,
                use_shown: false,
            })
        );
        let blended = vec![
            (0, 10, Some(110), true),
            (STEP, 11, Some(111), true),
            (2 * STEP, 12, Some(112), true),
        ];
        assert_eq!(
            pick_ahead_target(
                &blended,
                None,
                (0, false),
                true,
                10_000_000,
                interval,
                2,
                [Some(110), Some(111)],
                None
            ),
            Some(AheadPick::Pic {
                index: 2,
                use_shown: true,
            })
        );
        assert_eq!(
            pick_ahead_target(
                &pics[..2],
                Some((0, 2 * STEP)),
                (0, false),
                true,
                STEP - 10_000_000,
                interval,
                2,
                [Some(110), Some(111)],
                None
            ),
            Some(AheadPick::Upcoming(0))
        );
    }

    #[test]
    fn the_chain_goes_on_from_a_picture_drawn_as_decoded() {
        let none = [None; 2];
        let raws = [10, 11, 12];
        assert_eq!(
            chain_from(&raws, Some(11), false, true, true, none),
            Some(0)
        );
        assert_eq!(
            chain_from(&raws, Some(11), true, true, false, none),
            Some(0)
        );
        assert_eq!(
            chain_from(&raws, Some(12), true, true, false, none),
            Some(1)
        );
        assert_eq!(chain_from(&raws, None, true, true, false, none), None);
        assert_eq!(chain_from(&raws, Some(19), true, true, false, none), None);
        assert_eq!(chain_from(&raws, Some(11), true, false, false, none), None);
        let saved = [Some(19), None];
        assert_eq!(
            chain_from(&raws, Some(19), true, true, false, saved),
            Some(0)
        );
        assert_eq!(chain_from(&raws, Some(19), true, true, true, saved), None);

        let pics = [
            (0, 10, Some(110), true),
            (STEP, 11, Some(111), true),
            (2 * STEP, 12, None, false),
        ];
        let pick = |saved, tracked| {
            let (at, t, interval) = ((0, true), 1_000_000, 6_060_606);
            pick_ahead_target(&pics, None, at, true, t, interval, 3, saved, tracked)
        };
        let of = |index, use_shown| Some(AheadPick::Pic { index, use_shown });
        assert_eq!(pick([Some(10), None], None), of(1, false));
        assert_eq!(pick([Some(10), None], Some(111)), of(1, true));
        assert_eq!(pick([Some(10), Some(11)], None), of(2, false));
        assert_eq!(pick([Some(11), Some(12)], None), None);
    }

    #[test]
    fn camera_rife_debug_dedups_by_canonical_pair() {
        let dir = std::env::temp_dir().join(format!(
            "rpv-interp-debug-dedup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut interp = Interp::new(Mode::Camera);
        interp.debug = Some(crate::interp_debug::Debug::open_dir(dir.clone()).unwrap());
        let tb = rpv_core::Rational {
            num: 1,
            den: 1_000_000,
        };
        for raw_pair in [(10, 12), (11, 12)] {
            let input = CameraRifeInput {
                pan_pair: Some(raw_pair),
                canon_pair_a: Some(10),
                rep_ready: true,
                pair_ready: false,
                ..Default::default()
            };
            let _ = interp.poll_and_pick_camera_rife_pair(
                0, STEP, raw_pair, 1920, 1080, tb, 0.02, 6_060_606, false, input,
            );
        }
        drop(interp);
        let csv = std::fs::read_to_string(dir.join("pairs.csv")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let data_rows = csv.lines().skip(1).count();
        assert_eq!(data_rows, 1, "expected 1 deduped row, got:\n{csv}");
    }
}
