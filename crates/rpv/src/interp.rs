//! In-between pictures at each shown instant, built on the GPU from the distinct pictures around
//! it (see `rpv_vkvideo::Motion`), with the camera on its even path (see [`CameraPath`]).
//!
//! Analysis runs one pair at a time on the optical-flow queue and is never waited for: a pair not
//! ready when its instant comes shows the real picture (`LatePair`).
use crate::{
    motion_path::CameraPath,
    playback::{Frame, Playback, seconds},
};
use rpv_vkvideo::{AnalysisDetail, DeviceContext, GpuFrame, Motion, Pair, PairStats, PairVerdict};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

/// Whether pre-OSD screen-sized caching (`SavedCanvas`) and post-chain `synth_canvas`
/// run instead of synchronous pre-upscale `Motion::synth`.
/// Set `RPV_CHAIN_AHEAD=0` in the environment to revert to today's synchronous path for A/B proofs.
pub fn chain_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("RPV_CHAIN_AHEAD").is_some_and(|v| v == "0"))
}

/// Next source frame for sliced restoration: either borrowed from `Playback` or a blended `GpuFrame`.
pub enum NextAhead<'a> {
    Borrowed(&'a Frame),
    /// `raw`: the identity of the decoded picture behind `frame` (its device copy's, when it was
    /// decoded on the processor).
    OwnedGpu {
        frame: Frame,
        raw: u64,
    },
}
impl NextAhead<'_> {
    pub fn as_frame(&self) -> &Frame {
        match self {
            Self::Borrowed(f) => f,
            Self::OwnedGpu { frame, .. } => frame,
        }
    }
    pub fn raw(&self) -> u64 {
        match self {
            Self::Borrowed(f) => f.identity(),
            Self::OwnedGpu { raw, .. } => *raw,
        }
    }
}

/// Refreshes to wait before starting the next background pair analysis.
/// At `<= 85 Hz` (`interval_ns >= 12 ms`) or while filling the 4-picture lookahead window,
/// submit on the next refresh (`1`) so 60 Hz playback never stalls at 30 pairs/s.
/// Above ~100 Hz with lookahead full, keep ~12 ms pacing to avoid loading every refresh at once.
fn lookahead_gap(pics_len: usize, interval_ns: u64) -> u64 {
    if pics_len < 4 || interval_ns >= 12_000_000 {
        1
    } else {
        12_000_000u64.div_ceil(interval_ns.max(1)).max(1)
    }
}

/// Parameters for unified `RIFE-Canvas` synthesis in `Mode::Camera`.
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
}

/// Source identity helper for `Pic` (GPU handle or CPU `32x32` luma thumbnail).
pub enum PicSource {
    Gpu(GpuFrame),
    Cpu {
        id: u64,
        pts: i64,
        luma_thumb: [u16; 1024],
    },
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

/// Parameters for screen-space interpolation from already-restored canvas images `(A, B)` inside `Gpu`.
#[derive(Clone)]
pub struct CanvasSynth {
    pub id: u64,
    pub pts: i64,
    pub pair: Pair,
    pub raw_a: GpuFrame,
    pub raw_b: GpuFrame,
    pub pic_a: GpuFrame,
    pub pic_b: GpuFrame,
    pub alpha: f32,
    pub shift: [f32; 2],
    pub shift_at_a: [f32; 2],
    pub local: bool,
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
            Some(crate::stats::QualityOff::Setting) if setting == Mode::Camera && supported => {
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

/// Longest step between distinct pictures that is interpolated (phase 9).
const GAP_NS: i64 = 125_000_000;
/// Camera motion below this (source pixels) shows the real picture: nothing would move.
const STILL: f32 = 0.3;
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
/// Blended pictures kept at once (each holds an image of the motion module's pool of 24, beside the
/// processor copies, at most 8, and the syntheses on their way to the screen).
const MAX_BLENDS: usize = 6;
/// The neighbours of a blend, as pictures before (negative) and after the centre, and their base
/// weights; the centre weighs 3.
const TAPS: [(isize, f32); 4] = [(-2, 1.0), (-1, 2.0), (1, 2.0), (2, 1.0)];

/// The neighbours that enter the blend of picture `j`: relative picture, its offset onto `j`
/// (source pixels: the camera motion from `j` to it) and base weight, 0 when it stays out.
/// `links[i]` is the camera motion from picture `i` to `i + 1`, `None` across a cut or when the
/// pair is not known; a neighbour is out when a pair between it and `j` is `None` or still, or
/// when it is not in the slice.
fn kernel(links: &[Option<[f32; 2]>], j: usize) -> [(isize, [f32; 2], f32); 4] {
    TAPS.map(|(rel, weight)| {
        let pairs = if rel > 0 {
            links.get(j..j + rel as usize)
        } else {
            j.checked_sub(rel.unsigned_abs())
                .and_then(|from| links.get(from..j))
        };
        let sum = pairs.and_then(|pairs| {
            let mut sum = [0.0f32; 2];
            for pair in pairs {
                let g = (*pair)?;
                if g[0].hypot(g[1]) < STILL {
                    return None;
                }
                sum = [sum[0] + g[0], sum[1] + g[1]];
            }
            Some(sum)
        });
        match sum {
            Some(s) if rel > 0 => (rel, s, weight),
            Some(s) => (rel, [-s[0], -s[1]], weight),
            None => (rel, [0.0; 2], 0.0),
        }
    })
}

struct Built {
    /// Identity of the pair's first picture.
    pair: u64,
    frame: GpuFrame,
    instant: i64,
    step: (f32, [f32; 2]),
    taps: u8,
}

struct Pic {
    frame: GpuFrame,
    ns: i64,
    /// The file frame fed to the analysis right before this one (a repeat of the picture before,
    /// when a drawing is held); `None` for the first after a reset.
    before_ns: Option<i64>,
    /// The picture blended with its neighbours (camera mode), shown in its place.
    shown: Option<GpuFrame>,
    /// Pictures in `shown`, the centre included; 1 without a blend.
    taps: u8,
    /// A blend was tried (built, or none to build): not again.
    tried: bool,
}
impl Pic {
    fn new(frame: GpuFrame, ns: i64) -> Self {
        Self {
            frame,
            ns,
            before_ns: None,
            shown: None,
            taps: 1,
            tried: false,
        }
    }
}

/// What [`Interp::choose`] decided for an instant, before any GPU work.
#[derive(Debug, PartialEq)]
enum Choice {
    Hold(Kind),
    /// Between `pics[0]` and `pics[1]` at this fraction (quantized to 1/4096), with the camera
    /// `shift` from its file-time position.
    Between {
        alpha: f32,
        shift: [f32; 2],
    },
}

/// The invented pictures of "rife2x", from the GPU side (`neural_slices::PairedScheduler`).
pub trait Invented {
    /// The pair after a drawing held on twos or threes gets its three instants ([`want_2x`]);
    /// otherwise every pair gets only its middle one ([`Want2x::middle_only`]).
    fn phased(&self) -> bool;
    /// Drives the scheduler for this refresh: the file frame on screen, the three decoded after it
    /// (`Frame::identity()`) with their pair classifications, the instant of the pair beside
    /// the frame on screen (`neural_slices::shown_pair`) the picture rule wants, in eighths, and
    /// whether the refresh is held. Returns the invented frame of that pair, at the latest ready
    /// instant up to the wanted one, when the scheduler adopts it.
    fn pick(
        &mut self,
        on_screen: u64,
        ahead: [Option<u64>; 3],
        ahead_kind: [Option<crate::neural_slices::PairKind>; 3],
        want: Option<u32>,
        paused: bool,
    ) -> Option<GpuFrame>;
}

type MotionBuild = std::thread::JoinHandle<rpv_core::Result<Motion>>;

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
    /// "rife2x" (`mode` stays `All` for the label and the analysis): the file frame or the picture
    /// RIFE invented, never `Motion::synth`.
    pub rife2x: bool,
    /// Unified `RIFE-Canvas` Camera mode active: suppresses `CamFlow v1` and `blends`.
    pub camera_rife: bool,
    last_camera_rife: Option<(CameraRifeSynth, u64, (f32, [f32; 2]))>,
    last_camera_rife_debug_pair: Option<(u64, u64)>,
    motion: Option<Motion>,
    /// Shared neural pipeline bank reused across rebuilds and `CamFlow` mode switches.
    nn_bank: Option<Arc<rpv_nn::PipelineBank>>,
    /// The engine being built on another thread for a size: its shaders compile while the first
    /// picture's do. Nothing is interpolated until it is in.
    building: Option<(MotionBuild, (u32, u32), bool)>,
    /// Lazy background `CamFlow` builder spawned when switching into `Mode::Camera`.
    #[allow(clippy::type_complexity)]
    camflow_building: Option<(
        std::thread::JoinHandle<rpv_nn::Result<rpv_nn::CamFlow>>,
        (u32, u32),
    )>,
    camflow_failed: bool,
    /// The device `motion` (or the one being built) was built on.
    device: Option<Arc<DeviceContext>>,
    size: (u32, u32),
    /// The engine could not start on this device or failed, with its error; holds until the
    /// next file.
    pub unavailable: Option<crate::stats::EngineReason>,
    /// `unavailable` came from the lock alone (interpolation off): a mode that interpolates tries
    /// the engine again instead of inheriting it.
    lock_failed: bool,
    /// Distinct pictures in time order; `links[i]` is the pair from `pics[i]` to `pics[i + 1]`,
    /// `None` across a cut.
    pics: VecDeque<Pic>,
    links: VecDeque<Option<Pair>>,
    /// Decoded identities recently dropped as duplicates of the previous distinct picture.
    dups: VecDeque<u64>,
    flight: Option<Pic>,
    /// Newest timestamp handed to the analysis.
    fed_ns: Option<i64>,
    path: CameraPath,
    /// The last built picture, for the refreshes that reuse it.
    last: Option<Built>,
    /// The last screen-space synthesis spec, for refreshes that reuse it (`chain_ahead`).
    #[allow(clippy::type_complexity)]
    last_canvas: Option<(u64, CanvasSynth, i64, (f32, [f32; 2]), u8)>,
    /// Cached `shift_at_a` for `(path_gen, a_ns, b_ns, keep_shake)` across refreshes of one pair.
    #[allow(clippy::type_complexity)]
    shift_at_a_cache: Option<(u64, i64, i64, bool, [f32; 2])>,
    /// Refreshes since a picture was built, while every one since showed a built picture.
    built_ago: Option<u64>,
    /// Device time of a draw that processed a new picture (see [`Interp::set_picture_cost`]).
    picture_ns: Option<u64>,
    /// Device time of `record_synth_canvas` + overlay/encode (`3 -> 5`), when measured.
    synth_ns: Option<u64>,
    /// Device time of the network slice sent after each present.
    slice_ns: u64,
    stride: Stride,
    pumps: u64,
    next_begin: u64,
    /// Device copies of the newest processor pictures, by their identity: each is uploaded once,
    /// for analysis or to be shown.
    copies: VecDeque<(u64, GpuFrame)>,
    /// The fraction and camera shift of the last instant built (for the profile).
    pub last_step: (f32, [f32; 2]),
    /// The exact instant of the last picture built: its timestamp is rounded to the file's
    /// time base (a millisecond in Matroska).
    pub last_instant_ns: Option<i64>,
    /// Pictures in the one shown at the last instant built (1: no blend), for the profile.
    pub last_taps: u8,
    /// `RPV_BLEND=0`, read at start-up: no blends (for A/B proofs).
    no_blend: bool,
    blend_failed: bool,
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
}

impl Drop for Interp {
    fn drop(&mut self) {
        self.drop_building();
    }
}

impl Interp {
    pub fn new(mode: Mode) -> Self {
        let mut interp = Self::default();
        interp.mode = mode;
        interp.no_blend = std::env::var("RPV_BLEND").ok().as_deref() != Some("1");
        interp.debug = crate::interp_debug::Debug::from_env();
        interp.encoded_dump = EncodedDump::from_env();
        interp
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
    /// The motion engine is being built: nothing is interpolated until it is in.
    pub fn preparing(&self) -> bool {
        self.building.is_some()
    }
    /// The build itself is still running. A finished build waits for the next draw that needs
    /// it (in "rife2x" a decoded frame may never ask), so the fit cannot wait on `preparing`.
    pub fn building(&self) -> bool {
        self.building
            .as_ref()
            .is_some_and(|(build, _, _)| !build.is_finished())
    }
    /// What a draw of a new picture costs on the device, the image graph included, and the
    /// network slice every refresh carries: each built picture is one draw, so they are built
    /// only as often as the card can draw them beside the slices.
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
        self.pics.clear();
        self.links.clear();
        self.dups.clear();
        self.fed_ns = None;
        self.path.reset();
        self.last = None;
        self.last_canvas = None;
        self.last_camera_rife = None;
        self.last_camera_rife_debug_pair = None;
        self.stride.note_reset();
        self.shift_at_a_cache = None;
        self.copies.clear();
        self.flight = None;
        self.blend_failed = false;
        self.encoded_dump_tag = None;
        // An analysis in flight is dropped once the card finished what it runs of it.
        if let Some(motion) = self.motion.as_mut() {
            motion.cancel();
        }
    }
    /// The engine and every picture it holds go back to the device (hundreds of MB at 4K, the
    /// whole image array of the decoder they came from), once the card finished with them.
    /// It lets go of the device too: a device the player replaced must be gone before the new
    /// one draws (the driver's window code dies when an old instance goes later).
    pub fn release(&mut self) {
        self.device = None;
        self.drop_building();
        self.nn_bank = None;
        self.camflow_failed = false;
        if self.motion.take().is_some() {
            self.reset();
        }
    }

    /// Interpolation off, by choice or for want of the image graph: with the camera lock on, the
    /// analysis runs only to place the frame on screen ([`Self::lock_shift`]); nothing is built.
    pub fn hold(&mut self, ctx: Option<&Arc<DeviceContext>>, media: &Playback) {
        self.hold_before_draw(ctx, media);
        self.pump_after_draw(ctx, media, 16_666_667);
    }
    /// Pre-draw half of [`Self::hold`]: polls finished analysis and updates `lock_shift` without
    /// submitting new background analysis before `draw_video_with_synth` + `present()`.
    pub fn hold_before_draw(&mut self, ctx: Option<&Arc<DeviceContext>>, media: &Playback) {
        self.lock_shift = None;
        if !crate::motion_path::lock_on() || self.unavailable.is_some() {
            self.release();
            return;
        }
        let (Some(ctx), Some(shown)) = (ctx, media.current.as_ref()) else {
            return;
        };
        if let Err(e) = self.poll_only(ctx) {
            eprintln!("rpv: trava da câmera desligada: {e}");
            self.unavailable = Some(crate::stats::EngineReason::classify(&e.to_string()));
            self.lock_failed = true;
            self.motion = None;
            self.reset();
            return;
        }
        let ns = (seconds(shown.pts(), media.time_base) * 1e9).round() as i64;
        // Only the analysis' anchor is kept: what was shown before it goes back to the decoder.
        while self.pics.len() >= 2 && self.pics[1].ns <= ns {
            self.pics.pop_front();
            self.links.pop_front();
        }
        self.lock_shift = Some(self.path.hold_offset(ns));
    }
    /// Waits for the engine being built and drops it: its thread holds the device.
    fn drop_building(&mut self) {
        if let Some((build, _, _)) = self.building.take() {
            let _ = build.join();
        }
        if let Some((cf_build, _)) = self.camflow_building.take() {
            let _ = cf_build.join();
        }
    }
    fn ensure_nn_bank(&mut self, ctx: &Arc<DeviceContext>) -> Option<Arc<rpv_nn::PipelineBank>> {
        if let Some(bank) = &self.nn_bank {
            return Some(bank.clone());
        }
        let owner: Arc<dyn rpv_image_vk::production::DeviceOwner> = ctx.clone();
        match rpv_nn::PipelineBank::new(owner) {
            Ok(bank) => {
                let bank = Arc::new(bank);
                self.nn_bank = Some(bank.clone());
                Some(bank)
            }
            Err(_) => None,
        }
    }
    fn collect_camflow(&mut self) {
        if self
            .camflow_building
            .as_ref()
            .is_some_and(|(h, _)| h.is_finished())
        {
            let (handle, size) = self.camflow_building.take().unwrap();
            match handle.join() {
                Ok(Ok(cf))
                    if self.size == size && matches!(self.mode, Mode::Camera) && !self.rife2x =>
                {
                    if let Some(motion) = self.motion.as_mut()
                        && motion.has_flow()
                    {
                        motion.attach_camflow(cf);
                        self.last = None;
                        self.last_canvas = None;
                    }
                }
                Ok(Err(e)) => {
                    eprintln!("rpv-vkvideo: CamFlow unavailable, using legacy camera flow: {e}");
                    self.camflow_failed = true;
                }
                Err(_) => {
                    eprintln!("rpv-vkvideo: CamFlow builder panicked, using legacy camera flow");
                    self.camflow_failed = true;
                }
                Ok(Ok(_)) => {}
            }
        }
    }
    /// Takes in the engine built on another thread once it is done (`wait`: waits for it).
    fn collect(&mut self, wait: bool) -> rpv_core::Result<()> {
        if !self
            .building
            .as_ref()
            .is_some_and(|(build, _, _)| wait || build.is_finished())
        {
            return Ok(());
        }
        let (build, size, _) = self.building.take().unwrap();
        let motion = build
            .join()
            .map_err(|_| rpv_core::Error::Invalid("motion engine build panicked".into()))??;
        self.motion = Some(motion);
        self.size = size;
        self.camflow_failed = false;
        self.reset();
        self.collect_camflow();
        Ok(())
    }
    /// Non-blocking [`Interp::collect`]: collects a finished background build without stalling
    /// the UI thread while shaders compile, and turns interpolation off on failure.
    fn collect_ready(&mut self) -> Option<()> {
        if let Err(e) = self.collect(false) {
            eprintln!("rpv: interpolação desligada: {e}");
            self.unavailable = Some(crate::stats::EngineReason::classify(&e.to_string()));
            return None;
        }
        self.motion.is_some().then_some(())
    }

    /// The motion engine, for the copy of RIFE's output into one of its pool frames.
    pub fn motion_mut(&mut self) -> Option<&mut Motion> {
        self.motion.as_mut()
    }

    /// "rife2x": the file frame on screen, or the picture RIFE invented between it and the next
    /// drawing; the pair analysis in `pump` keeps running for the cut, duplicate and difference.
    fn frame_2x(
        &mut self,
        media: &Playback,
        t: f64,
        held: bool,
        invented: Option<&mut dyn Invented>,
    ) -> (Option<Frame>, Kind) {
        self.last_step = (0.0, [0.0; 2]);
        self.last_instant_ns = None;
        let on_screen = media.current.as_ref().map(Frame::identity);
        let mut next = media.upcoming().map(Frame::identity);
        let ahead = [next.next(), next.next(), next.next()];
        if held {
            if let (Some(source), Some(on)) = (invented, on_screen) {
                source.pick(on, ahead, [None; 3], None, true);
            }
            return (self.own(media).map(Frame::Gpu), Kind::HoldOff);
        }
        let t_ns = (t * 1e9).round() as i64;
        while self.pics.len() >= 2 && self.pics[1].ns <= t_ns {
            self.pics.pop_front();
            self.links.pop_front();
        }
        let want = self.want_2x(t_ns, false);
        let want = if invented.as_ref().is_some_and(|s| s.phased()) {
            want
        } else {
            want.middle_only()
        };
        // The pair the rule names is (the file frame shown right before the next drawing, that
        // drawing): a held drawing's repeats are not in `pics`, so `pics[1]` must be the first
        // frame ahead past the repeats of the one on screen.
        let b = self.pics.get(1).map(|p| p.frame.identity());
        let ahead_kind = ahead.map(|id| id.and_then(|id| self.pair_kind_2x(id)));
        let rule_pair = on_screen.is_some_and(|on| rule_pair_2x(on, ahead, ahead_kind, b));
        let want = pair_2x(want, rule_pair);
        let frame = match (invented, on_screen) {
            (Some(source), Some(on)) => source.pick(on, ahead, ahead_kind, want.instant(), false),
            _ => None,
        };
        let (show, kind) = shown_2x(want, frame.is_some(), rule_pair);
        match frame.filter(|_| show) {
            Some(f) => (Some(Frame::Gpu(f)), kind),
            None => (self.own(media).map(Frame::Gpu), kind),
        }
    }

    /// Convenience wrapper that polls, picks, and immediately submits lookahead (used by tests).
    /// The live player loop calls [`Self::poll_and_pick`] before drawing and
    /// [`Self::pump_after_draw`] after `present()` so lookahead never blocks `render_done`.
    pub fn frame(
        &mut self,
        ctx: Option<&Arc<DeviceContext>>,
        media: &Playback,
        t: f64,
        interval_ns: u64,
        held: bool,
        invented: Option<&mut dyn Invented>,
    ) -> (Option<Frame>, Option<CanvasSynth>, Kind) {
        let picked = self.poll_and_pick(ctx, media, t, interval_ns, held, invented, Target::Canvas);
        self.pump_after_draw(ctx, media, interval_ns);
        picked
    }

    /// Pre-draw phase for unified `RIFE-Canvas` `Mode::Camera`. Uses linear `t` (no parabola shift),
    /// skips `CamFlow v1` and `blends`, and runs the cold-GPU-guarded adaptive stride ladder.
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
        let built_ago = self.built_ago.take().map(|n| n + 1);
        if held {
            self.stride.note_hold(interval_ns);
            return (None, Kind::HoldOff);
        }
        let Some(frame_a) = media.current.as_ref() else {
            return (None, Kind::HoldGap);
        };
        let Some(frame_b) = media.upcoming().next() else {
            return (None, Kind::HoldGap);
        };
        let to_ns = |f: &Frame| (seconds(f.pts(), media.time_base) * 1e9).round() as i64;
        let (a_ns, b_ns) = input.span.unwrap_or_else(|| (to_ns(frame_a), to_ns(frame_b)));
        let t_ns = (t * 1e9).round() as i64;
        let pair = input.pan_pair.unwrap_or((frame_a.identity(), frame_b.identity()));
        let pixels = f64::from(frame_a.width()) * f64::from(frame_a.height());
        let min_floor = if input.no_coop || (pixels > 1920.0 * 1080.0 && interval_ns <= 10_000_000) {
            2
        } else {
            1
        };
        let eff_synth_ns = self.synth_ns.map(|s| {
            if self.stride.current >= 2 && input.last_was_sliced {
                s.saturating_add(self.stride.sliced_half1_est_ns.max(1_000_000))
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
        if let Some(d) = self.debug.as_mut()
            && let Some(pan_pair) = input.pan_pair
            && input.rep_ready
            && self.last_camera_rife_debug_pair != Some(pan_pair)
        {
            self.last_camera_rife_debug_pair = Some(pan_pair);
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
        if let Some((cs, step)) = camera_rife_try_reuse(
            self.last_camera_rife.as_ref(),
            pair.0,
            built_ago,
            cur_stride,
            input.is_cut,
            input.is_dup,
            input.rep_ready,
            input.is_pan,
        ) {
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
        if !input.is_pan {
            return (None, Kind::Source);
        }
        if !input.pair_ready {
            return (None, Kind::LatePair);
        }
        let t_frac = ((t_ns - a_ns) as f64 / (b_ns - a_ns).max(1) as f64)
            .clamp(1.0 / 128.0, 127.0 / 128.0) as f32;
        let pts = ((a_ns + ((b_ns - a_ns) as f64 * f64::from(t_frac)).round() as i64) as f64
            / 1e9
            * (media.time_base.den as f64 / media.time_base.num.max(1) as f64))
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
            is_pan: true,
            run: input.run,
        };
        let step = (t_frac, [0.0, 0.0]);
        self.last_camera_rife = Some((cs.clone(), pair.0, step));
        self.built_ago = Some(0);
        self.last_step = step;
        self.last_instant_ns = Some(t_ns);
        (Some(cs), Kind::Interp)
    }

    /// Pre-draw phase: polls finished motion analysis and selects the frame or `CanvasSynth`
    /// for the current refresh, without submitting new background analysis or lookahead blends.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_and_pick(
        &mut self,
        ctx: Option<&Arc<DeviceContext>>,
        media: &Playback,
        t: f64,
        interval_ns: u64,
        held: bool,
        invented: Option<&mut dyn Invented>,
        target: Target,
    ) -> (Option<Frame>, Option<CanvasSynth>, Kind) {
        self.proof_pause = std::time::Duration::ZERO;
        self.last_taps = 1;
        self.encoded_dump_tag = None;
        // Any refresh that does not show a built picture ends the run that may reuse one.
        let built_ago = self.built_ago.take().map(|n| n + 1);
        self.lock_shift = None;
        if self.mode == Mode::Off {
            self.hold_before_draw(ctx, media);
            return (None, None, Kind::HoldOff);
        }
        if std::mem::take(&mut self.lock_failed) {
            self.unavailable = None;
        }
        if self.unavailable.is_some() {
            self.release();
            return (None, None, Kind::HoldOff);
        }
        let Some(ctx) = ctx else {
            return (None, None, Kind::HoldOff);
        };
        if let Err(e) = self.poll_only(ctx) {
            eprintln!("rpv: interpolação desligada: {e}");
            self.unavailable = Some(crate::stats::EngineReason::classify(&e.to_string()));
            self.motion = None;
            self.reset();
            return (None, None, Kind::HoldOff);
        }
        if self.rife2x {
            let (frame, kind) = self.frame_2x(media, t, held, invented);
            return (frame, None, kind);
        }
        // Every refresh that leaves the file's frame on screen (a hold, a pause, a fallback) moves
        // it onto the lock; the returns of a built picture clear this, its shift being its own.
        // Keyed by the frame shown: a repeat has its own decision.
        if crate::motion_path::lock_on()
            && let Some(shown) = &media.current
        {
            let ns = (seconds(shown.pts(), media.time_base) * 1e9).round() as i64;
            self.lock_shift = Some(self.path.hold_offset(ns));
        }
        if held {
            return (self.own(media).map(Frame::Gpu), None, Kind::HoldOff);
        }
        let to_ns = |f: &Frame| (seconds(f.pts(), media.time_base) * 1e9).round() as i64;
        // Steady shows the player's own picture: the one its clock chose, whose timestamp may
        // be a time-base quantum past the even instant.
        let t_ns = match (&media.current, self.mode) {
            (Some(f), Mode::Steady) => to_ns(f),
            _ => (t * 1e9).round() as i64,
        };
        while self.pics.len() >= 2 && self.pics[1].ns <= t_ns {
            self.pics.pop_front();
            self.links.pop_front();
        }
        // What is shown keeps its lock from now on: the frame on screen, and the next picture
        // where in-betweens glide to it (Steady shows each frame alone: more is known by its turn).
        self.path.settle(t_ns);
        if self.mode != Mode::Steady
            && let Some(b) = self.pics.get(1)
        {
            self.path.settle(b.ns);
        }
        let choice = self.choose(t_ns);
        self.last_step = (0.0, [0.0; 2]);
        self.last_instant_ns = None;
        let Choice::Between {
            mut alpha,
            mut shift,
        } = choice
        else {
            let Choice::Hold(kind) = choice else {
                unreachable!()
            };
            return (self.own(media).map(Frame::Gpu), None, kind);
        };
        let (a_ns, b_ns) = (self.pics[0].ns, self.pics[1].ns);
        // Real presentation deadline for `pics[1]`: if its symmetric lookahead never finished
        // before it reached the screen (e.g. EOF), finalize its blend once right now.
        if !self.pics[1].tried {
            self.blends(true);
        }
        let dump_encoded = self.mode.between()
            && self.links.front().is_some_and(Option::is_some)
            && self
                .encoded_dump
                .as_mut()
                .is_some_and(|d| d.want(a_ns, b_ns, t_ns));
        if dump_encoded {
            alpha = 0.5;
            shift = if self.mode == Mode::Camera {
                [0.0, 0.0]
            } else {
                self.path
                    .shift(a_ns, b_ns, a_ns + (b_ns - a_ns) / 2, self.mode != Mode::All)
            };
            if let Some(Some(pair)) = self.links.front() {
                self.encoded_dump_tag = Some((
                    a_ns,
                    b_ns,
                    pair.stats.global,
                    shift,
                    self.pics[0].taps,
                    self.pics[1].taps,
                ));
            }
        }
        let instant = a_ns + ((b_ns - a_ns) as f64 * f64::from(alpha)).round() as i64;
        let pixels = f64::from(self.size.0) * f64::from(self.size.1);
        let stride = self.stride.next(
            stride(
                pixels,
                self.picture_ns,
                self.synth_ns,
                self.slice_ns,
                interval_ns,
            ),
            interval_ns,
        );
        let a = self.pics[0].frame.identity();
        if self.mode.between() && self.debug.as_mut().is_some_and(|d| d.wants(a_ns, b_ns)) {
            if std::env::var_os("RPV_TEST_AUDIO_CLOCK").is_some() {
                self.proof_pause = media.audio.proof_dump(|| self.dump_pair());
            } else {
                self.dump_pair();
            }
        }
        // Original consumes video planes directly and cannot draw a deferred CanvasSynth.
        if target == Target::Canvas && chain_ahead() {
            if !dump_encoded
                && let Some((last_pair, synth, last_instant, step, taps)) = &self.last_canvas
                && reuses(self.mode, *last_pair == a, built_ago, stride)
            {
                self.built_ago = built_ago;
                self.last_step = *step;
                self.last_taps = *taps;
                self.last_instant_ns = Some(if self.mode == Mode::Steady {
                    t_ns
                } else {
                    *last_instant
                });
                self.lock_shift = None;
                return (None, Some(synth.clone()), Kind::Interp);
            }
            let Some(Some(pair)) = self.links.front() else {
                self.encoded_dump_tag = None;
                return (None, None, Kind::HoldCut);
            };
            let camera = self.mode == Mode::Camera;
            let shown = |p: &Pic| match &p.shown {
                Some(blend) if camera => blend.clone(),
                _ => p.frame.clone(),
            };
            // The profile counts the picture sampled: a alone in the camera modes, the nearer in All.
            let taps = self.pics[usize::from(alpha > 0.5 && self.mode == Mode::All)].taps;
            let keep_shake = self.mode != Mode::All;
            let path_gen = self.path.generation();
            let shift_at_a = if camera {
                [0.0, 0.0]
            } else {
                match self.shift_at_a_cache {
                    Some((g, a, b, ks, v))
                        if g == path_gen && a == a_ns && b == b_ns && ks == keep_shake =>
                    {
                        v
                    }
                    _ => {
                        let v = self.path.shift(a_ns, b_ns, a_ns, keep_shake);
                        self.shift_at_a_cache = Some((path_gen, a_ns, b_ns, keep_shake, v));
                        v
                    }
                }
            };
            let synth = CanvasSynth {
                id: rpv_core::next_picture_id(),
                pts: self.pics[0].frame.pts
                    + ((self.pics[1].frame.pts - self.pics[0].frame.pts) as f64 * f64::from(alpha))
                        .round() as i64,
                pair: pair.clone(),
                raw_a: self.pics[0].frame.clone(),
                raw_b: self.pics[1].frame.clone(),
                pic_a: shown(&self.pics[0]),
                pic_b: shown(&self.pics[1]),
                alpha,
                shift,
                shift_at_a,
                local: self.mode == Mode::All,
            };
            self.last_taps = taps;
            self.last_step = (alpha, shift);
            self.last_instant_ns = Some(if self.mode == Mode::Steady {
                t_ns
            } else {
                instant
            });
            self.built_ago = Some(0);
            if !dump_encoded {
                self.last_canvas = Some((a, synth.clone(), instant, (alpha, shift), taps));
            }
            self.lock_shift = None;
            return (None, Some(synth), Kind::Interp);
        }
        // Steady: one picture per source picture, its place fixed when first shown.
        if !dump_encoded
            && let Some(last) = &self.last
            && reuses(self.mode, last.pair == a, built_ago, stride)
        {
            self.built_ago = built_ago;
            // The picture reused shows its own instant, not this refresh's; steady shows the
            // file's own picture (a repeated drawing reuses the first one's).
            self.last_step = last.step;
            self.last_taps = last.taps;
            self.last_instant_ns = Some(if self.mode == Mode::Steady {
                t_ns
            } else {
                last.instant
            });
            self.lock_shift = None;
            return (Some(Frame::Gpu(last.frame.clone())), None, Kind::Interp);
        }
        let (Some(motion), Some(Some(pair))) = (self.motion.as_mut(), self.links.front()) else {
            self.encoded_dump_tag = None;
            return (None, None, Kind::HoldCut);
        };
        // Camera mode samples the blends; the others, and a picture without one, the picture.
        let camera = self.mode == Mode::Camera;
        fn shown(p: &Pic, camera: bool) -> &GpuFrame {
            match &p.shown {
                Some(blend) if camera => blend,
                _ => &p.frame,
            }
        }
        match motion.synth(
            pair,
            &self.pics[0].frame,
            &self.pics[1].frame,
            shown(&self.pics[0], camera),
            shown(&self.pics[1], camera),
            alpha,
            shift,
            if camera {
                [0.0, 0.0]
            } else {
                self.path.shift(a_ns, b_ns, a_ns, self.mode != Mode::All)
            },
            self.mode == Mode::All,
        ) {
            Ok(frame) => {
                // The profile counts the picture sampled: a alone in the camera modes, the nearer in All.
                let taps = self.pics[usize::from(alpha > 0.5 && self.mode == Mode::All)].taps;
                self.last_taps = taps;
                self.last_step = (alpha, shift);
                self.last_instant_ns = Some(if self.mode == Mode::Steady {
                    t_ns
                } else {
                    instant
                });
                self.built_ago = Some(0);
                self.last = Some(Built {
                    pair: a,
                    frame: frame.clone(),
                    instant,
                    step: (alpha, shift),
                    taps,
                });
                self.lock_shift = None;
                (Some(Frame::Gpu(frame)), None, Kind::Interp)
            }
            Err(e) => {
                eprintln!("rpv: interpolação desligada: {e}");
                self.unavailable = Some(crate::stats::EngineReason::classify(&e.to_string()));
                self.motion = None;
                self.reset();
                self.encoded_dump_tag = None;
                (None, None, Kind::HoldOff)
            }
        }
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

    /// The decoded (and in Camera mode, blended) frame the restoration network should slice ahead
    /// for the next source endpoint. When pre-OSD screen-sized caching is active, `(pics[0], pics[1])`
    /// already live on screen once restored, so slicing runs on `pics[2]` as soon as its camera
    /// blend finishes or by the deadline needed for `slices` refreshes before `pics[1].ns`.
    /// A picture drawn as decoded (`kind` not `Interp`) is followed by the next one decoded; in
    /// Camera the chain goes on from it under the file's own names.
    #[allow(clippy::too_many_arguments)]
    pub fn next_ahead_frame<'a>(
        &self,
        media: &'a Playback,
        t: f64,
        interval_ns: u64,
        held: bool,
        kind: Kind,
        slices: usize,
        saved_ids: [Option<u64>; 2],
        tracked_id: Option<u64>,
    ) -> Option<NextAhead<'a>> {
        let decoded = media.upcoming().next();
        let own = kind != Kind::Interp;
        let next = match decoded {
            Some(Frame::Gpu(g)) => Some(g.identity()),
            Some(Frame::Cpu(c)) => self
                .copies
                .iter()
                .find(|(id, _)| *id == c.identity())
                .map(|(_, g)| g.identity()),
            None => None,
        };
        let raws: Vec<u64> = self
            .pics
            .iter()
            .take(3)
            .map(|p| p.frame.identity())
            .collect();
        let at = chain_from(&raws, next, own, self.mode == Mode::Camera, held, saved_ids);
        let (true, Some(at)) = (
            chain_ahead()
                && self.mode != Mode::Off
                && self.unavailable.is_none()
                && !self.rife2x
                && !self.camera_rife
                && !self.pics.is_empty(),
            at,
        ) else {
            return decoded.map(NextAhead::Borrowed);
        };
        let camera = self.mode == Mode::Camera
            && !self.no_blend
            && Motion::scale_for(self.size.0, self.size.1) == 1;
        let t_ns = (t * 1e9).round() as i64;
        next_ahead_from_pics(
            &self.pics,
            media.upcoming(),
            media.time_base,
            (at, own),
            camera,
            t_ns,
            interval_ns,
            slices,
            saved_ids,
            tracked_id,
        )
    }

    /// The player's own picture when it was decoded on the processor: its device copy (uploaded
    /// once), so the image graph keeps one input layout once the motion engine is ready. Never
    /// blocks the UI thread while `Motion::new` compiles shaders in the background.
    fn own(&mut self, media: &Playback) -> Option<GpuFrame> {
        let Some(Frame::Cpu(current)) = &media.current else {
            return None;
        };
        self.collect_ready()?;
        let motion = self.motion.as_mut()?;
        copy_of(&mut self.copies, current.identity(), || {
            motion.upload(current)
        })
        .ok()
    }
    /// The device frame a "rife2x" run reads for `frame`: a decoded one as it is, a processor one
    /// as its device copy, uploaded now only if neither the analysis nor the screen asked first.
    /// `None` when that upload fails or the engine is not built for the frame's size yet.
    pub fn device_frame(&mut self, frame: &Frame) -> Option<GpuFrame> {
        match frame {
            Frame::Gpu(g) => Some(g.clone()),
            Frame::Cpu(c) => {
                self.collect_ready()?;
                let motion = self
                    .motion
                    .as_mut()
                    .filter(|_| self.size == (c.width, c.height))?;
                copy_of(&mut self.copies, c.identity(), || motion.upload(c)).ok()
            }
        }
    }

    /// The next picture to restore ahead, of the same kind as the one on screen: with interpolation
    /// on, a processor picture is drawn from its device copy (as in `own`), so the network must
    /// start on that copy, under the name it will be drawn with. Without a copy it stays as it is.
    pub fn ahead_on_device<'a>(&mut self, next: Option<NextAhead<'a>>) -> Option<NextAhead<'a>> {
        if self.mode == Mode::Off || self.unavailable.is_some() {
            return next;
        }
        match next {
            Some(NextAhead::Borrowed(f @ Frame::Cpu(_))) => Some(match self.device_frame(f) {
                Some(g) => NextAhead::OwnedGpu {
                    raw: g.identity(),
                    frame: Frame::Gpu(g),
                },
                None => NextAhead::Borrowed(f),
            }),
            next => next,
        }
    }

    fn pair_kind_2x(&self, id: u64) -> Option<crate::neural_slices::PairKind> {
        if self.dups.contains(&id) {
            return Some(crate::neural_slices::PairKind::Duplicate);
        }
        let i = self.pics.iter().position(|p| p.frame.identity() == id)?;
        if i == 0 {
            return None;
        }
        match self.links.get(i - 1)? {
            None => Some(crate::neural_slices::PairKind::Cut),
            Some(pair) if pair.stats.diff_mean > SCENE_CHANGE_DIFF => {
                Some(crate::neural_slices::PairKind::Cut)
            }
            Some(_) => Some(crate::neural_slices::PairKind::Motion),
        }
    }

    /// The "rife2x" rule at `t_ns` (after the pictures before it were dropped, as in `frame`).
    pub fn want_2x(&self, t_ns: i64, held: bool) -> Want2x {
        let span = match (self.pics.front(), self.pics.get(1)) {
            (Some(a), Some(b)) => Some(Span2x {
                a_ns: a.ns,
                b_ns: b.ns,
                before_b_ns: b.before_ns.map_or(a.ns, |n| n.max(a.ns)),
                pair: self.links[0].as_ref().map(|p| p.stats),
            }),
            _ => None,
        };
        let repeats = !self.pics.is_empty() && self.flight.as_ref().is_none_or(|f| f.ns > t_ns);
        want_2x(span, repeats, t_ns, held)
    }

    /// `RPV_INTERP_DUMP_PTS` / `RPV_INTERP_DUMP_EVERY`: the pair `pics[0]`, `pics[1]` built at fixed
    /// fractions, saved with its pictures (see [`crate::interp_debug`]).
    fn dump_pair(&mut self) {
        let (Some(motion), Some(Some(pair)), Some(debug)) = (
            self.motion.as_mut(),
            self.links.front(),
            self.debug.as_mut(),
        ) else {
            return;
        };
        let (a, b) = (&self.pics[0], &self.pics[1]);
        let camera = self.mode == Mode::Camera;
        let shown = |p: &Pic| match &p.shown {
            Some(blend) if camera => blend.clone(),
            _ => p.frame.clone(),
        };
        let taps = (a.taps, b.taps);
        let none = [0.0; 2];
        let ran = motion.camflow_ran(pair);
        debug.save(
            &format!("{}-a", a.ns),
            &a.frame,
            a.ns,
            b.ns,
            -1,
            none,
            taps,
            ran,
        );
        debug.save(
            &format!("{}-b", a.ns),
            &b.frame,
            a.ns,
            b.ns,
            4097,
            none,
            taps,
            ran,
        );
        for alpha in crate::interp_debug::DUMP_ALPHAS {
            let instant = a.ns + ((b.ns - a.ns) as f64 * f64::from(alpha)).round() as i64;
            let shift = if camera {
                [0.0, 0.0]
            } else {
                self.path.shift(a.ns, b.ns, instant, self.mode != Mode::All)
            };
            let q12 = (alpha * 4096.0).round() as i64;
            let built = motion.synth(
                pair,
                &a.frame,
                &b.frame,
                &shown(a),
                &shown(b),
                alpha,
                shift,
                if camera {
                    [0.0, 0.0]
                } else {
                    self.path.shift(a.ns, b.ns, a.ns, self.mode != Mode::All)
                },
                self.mode == Mode::All,
            );
            if let Ok(f) = built {
                debug.save(
                    &format!("{}-{q12}", a.ns),
                    &f,
                    a.ns,
                    b.ns,
                    q12,
                    shift,
                    taps,
                    ran,
                );
            }
        }
    }

    fn choose(&self, t_ns: i64) -> Choice {
        let span = match (self.pics.front(), self.pics.get(1)) {
            (Some(a), Some(b)) => {
                Some((a.ns, b.ns, self.links[0].as_ref().map(|p| p.stats.global)))
            }
            _ => None,
        };
        // Every picture up to the instant was measured a repeat of the newest distinct one: the
        // one in analysis, if any, comes later.
        let repeats = !self.pics.is_empty() && self.flight.as_ref().is_none_or(|f| f.ns > t_ns);
        let moves = crate::motion_path::scaler_moves();
        let camflow = self.mode == Mode::Camera
            && self
                .links
                .front()
                .and_then(Option::as_ref)
                .is_some_and(|p| self.motion.as_ref().is_some_and(|m| m.camflow_ran(p)));
        decide(self.mode, &self.path, span, repeats, t_ns, moves, camflow)
    }

    /// Builds the blend of one picture, the first waiting for it (see [`blend_target`]): camera
    /// mode only, with at least one neighbour in, up to 1080p. It is only submitted: the syntheses
    /// that sample it wait for it on the device. A failure shows the original, told once.
    /// `deadline`: true only when `pics[1]` is about to be presented (never while background
    /// analysis is still filling the lookahead window).
    fn blends(&mut self, deadline: bool) {
        let (w, h) = self.size;
        if self.mode != Mode::Camera || self.no_blend || Motion::scale_for(w, h) > 1 {
            for pic in &mut self.pics {
                (pic.shown, pic.taps, pic.tried) = (None, 1, false);
            }
            if let Some(d) = self.debug.as_mut() {
                d.skip(&format!("off mode={:?} size={w}x{h}", self.mode));
            }
            return;
        }
        let Some(motion) = self.motion.as_mut() else {
            return;
        };
        if self.pics.iter().filter(|p| p.shown.is_some()).count() >= MAX_BLENDS {
            return;
        }
        let known = |l: &Option<Pair>| l.as_ref().map(|p| p.stats.global);
        let links: Vec<_> = self.links.iter().map(known).collect();
        let tried: Vec<_> = self.pics.iter().map(|p| p.tried).collect();
        let Some(j) = blend_target(&tried, &links, deadline && self.flight.is_none()) else {
            if let Some(d) = self.debug.as_mut() {
                d.skip(&format!(
                    "no target pics={} links={}",
                    tried.len(),
                    links.len()
                ));
            }
            return;
        };
        self.pics[j].tried = true;
        // A shot that ended short or sits strictly pinned on the scaler lock is shown as drawn.
        let scaler_pinned = crate::motion_path::scaler_moves()
            && self
                .pics
                .get(j + 1)
                .is_some_and(|n| self.path.both_pinned(self.pics[j].ns, n.ns))
            && j.checked_sub(1)
                .is_none_or(|p| self.path.both_pinned(self.pics[p].ns, self.pics[j].ns));
        if self.path.brief(self.pics[j].ns) || scaler_pinned {
            if let Some(d) = self.debug.as_mut() {
                d.blend(
                    self.pics[j].ns,
                    if scaler_pinned { "pinned" } else { "brief" },
                    1,
                );
            }
            return;
        }
        let mut others = Vec::new();
        for (rel, offset, weight) in kernel(&links, j) {
            if weight > 0.0 {
                others.push((
                    &self.pics[(j as isize + rel) as usize].frame,
                    offset,
                    weight,
                ));
            }
        }
        let ns = self.pics[j].ns;
        if others.is_empty() {
            if let Some(d) = self.debug.as_mut() {
                d.blend(ns, "none", 1);
            }
            return;
        }
        let taps = 1 + others.len() as u8;
        let result = motion.blend(&self.pics[j].frame, &others);
        if let Some(d) = self.debug.as_mut() {
            let what = match &result {
                Ok(_) => "ok".to_string(),
                Err(e) => format!("{e}").replace(',', ";"),
            };
            d.blend(ns, &what, taps);
        }
        match result {
            Ok(frame) => {
                self.pics[j].taps = taps;
                self.pics[j].shown = Some(frame);
            }
            // The pool keeps images for the syntheses: this picture shows as it is.
            Err(rpv_core::Error::Unsupported(_)) => {}
            Err(e) => {
                if !std::mem::replace(&mut self.blend_failed, true) {
                    eprintln!("rpv: mistura desligada neste quadro: {e}");
                }
            }
        }
    }

    fn analysis_detail(&self) -> AnalysisDetail {
        match self.mode {
            Mode::Off => AnalysisDetail::LockOnly,
            Mode::Steady => AnalysisDetail::SteadyOnly,
            Mode::Camera => AnalysisDetail::CameraOnly,
            Mode::All => AnalysisDetail::AllMode,
        }
    }

    /// Polls a finished analysis and updates `pics`/`links`/`path`; never submits new GPU work.
    fn poll_only(&mut self, ctx: &Arc<DeviceContext>) -> rpv_core::Result<()> {
        // A new device (image quality or deband changed): nothing of the old one is usable.
        if self.device.as_ref().is_some_and(|d| !Arc::ptr_eq(d, ctx)) {
            self.drop_building();
            self.motion = None;
            self.nn_bank = None;
            self.camflow_failed = false;
            self.device = None;
            self.reset();
        }
        // Leaving `rife2x` or `camera_rife` on a diff-only engine needs a full build before synthesis.
        if self.motion.as_ref().is_some_and(|m| !m.has_flow())
            && !self.rife2x
            && !self.camera_rife
        {
            self.motion = None;
            self.reset();
        }
        // An engine built on another thread comes in here, before a frame is picked.
        self.collect(false)?;
        self.collect_camflow();
        if matches!(self.mode, Mode::Camera)
            && !self.rife2x
            && !self.camera_rife
            && !self.camflow_failed
            && self.camflow_building.is_none()
            && self
                .motion
                .as_ref()
                .is_some_and(|m| m.has_flow() && !m.has_camflow())
            && std::env::var_os("RPV_CAMFLOW").as_deref() != Some(std::ffi::OsStr::new("0"))
        {
            let size = self.size;
            let owner: Arc<dyn rpv_image_vk::production::DeviceOwner> = ctx.clone();
            let bank = self.ensure_nn_bank(ctx);
            let handle = std::thread::spawn(move || {
                rpv_nn::CamFlow::new_with_bank(owner, [size.0, size.1], rpv_nn::NN_BUDGET, bank)
            });
            self.camflow_building = Some((handle, size));
        }
        if let Some(motion) = self.motion.as_mut()
            && let Some(pair) = motion.poll()?
        {
            let b = self.flight.take();
            if let Some(b) = b
                && self
                    .pics
                    .back()
                    .is_some_and(|a| a.frame.identity() == pair.a)
                && b.frame.identity() == pair.b
            {
                if let Some(d) = self.debug.as_mut() {
                    d.pair(b.ns, &pair.stats, motion.camflow_ran(&pair));
                }
                match pair.stats.verdict() {
                    PairVerdict::Duplicate => {
                        self.path.push_repeat(b.ns, pair.stats.global);
                        if self.dups.len() >= 16 {
                            self.dups.pop_front();
                        }
                        self.dups.push_back(b.frame.identity());
                    }
                    PairVerdict::Motion => {
                        self.path.push(b.ns, Some(pair.stats.global));
                        self.links.push_back(Some(pair));
                        self.pics.push_back(b);
                    }
                    PairVerdict::Cut => {
                        self.path.push(b.ns, None);
                        self.links.push_back(None);
                        self.pics.push_back(b);
                    }
                }
            }
        }
        Ok(())
    }

    /// Post-draw phase: submits lookahead camera blends and the next background pair analysis
    /// AFTER `draw_video_with_synth` + `present()` so analysis never delays `render_done`.
    pub fn pump_after_draw(
        &mut self,
        ctx: Option<&Arc<DeviceContext>>,
        media: &Playback,
        interval_ns: u64,
    ) {
        if self.unavailable.is_some() {
            return;
        }
        if self.mode == Mode::Off && !crate::motion_path::lock_on() {
            return;
        }
        let Some(ctx) = ctx else {
            return;
        };
        if let Err(e) = self.pump_submit(ctx, media, interval_ns) {
            if self.mode == Mode::Off {
                eprintln!("rpv: trava da câmera desligada: {e}");
                self.lock_failed = true;
            } else {
                eprintln!("rpv: interpolação desligada: {e}");
            }
            self.unavailable = Some(crate::stats::EngineReason::classify(&e.to_string()));
            self.motion = None;
            self.reset();
        }
    }

    fn pump_submit(
        &mut self,
        ctx: &Arc<DeviceContext>,
        media: &Playback,
        interval_ns: u64,
    ) -> rpv_core::Result<()> {
        self.pumps += 1;
        self.blends(false);
        if self.motion.as_ref().is_some_and(Motion::busy) || self.pumps < self.next_begin {
            return Ok(());
        }
        let to_ns = |f: &Frame| (seconds(f.pts(), media.time_base) * 1e9).round() as i64;
        let next = media
            .current
            .iter()
            .chain(media.upcoming())
            .find(|f| self.fed_ns.is_none_or(|fed| to_ns(f) > fed));
        let Some(next) = next else { return Ok(()) };
        let ns = to_ns(next);
        let before_ns = self.fed_ns;
        self.fed_ns = Some(ns);
        let size = (next.width(), next.height());
        let ten = match next {
            Frame::Gpu(g) => g.format != ash::vk::Format::G8_B8R8_2PLANE_420_UNORM,
            Frame::Cpu(c) => c.format.bit_depth() > 8,
        };
        // Card frames: the pool at the storage the pictures made from them will have.
        let model = match next {
            Frame::Gpu(g) => Some(g),
            Frame::Cpu(_) => None,
        };
        if self.motion.is_none() || self.size != size {
            self.motion = None;
            if self
                .building
                .as_ref()
                .is_some_and(|(_, s, diff_only)| {
                    *s != size || (*diff_only && !self.rife2x && !self.camera_rife)
                })
            {
                self.drop_building();
            }
            if self
                .camflow_building
                .as_ref()
                .is_some_and(|(_, s)| *s != size)
            {
                if let Some((h, _)) = self.camflow_building.take() {
                    let _ = h.join();
                }
                self.camflow_failed = false;
            }
            // The flow's quality level follows the time between source pictures.
            let times: Vec<i64> = media
                .current
                .iter()
                .chain(media.upcoming())
                .take(2)
                .map(to_ns)
                .collect();
            let source_ns = match times[..] {
                [a, b] if b > a => (b - a) as u64,
                _ => 41_708_333,
            };
            if self.building.is_none() {
                let want_camflow =
                    matches!(self.mode, Mode::Camera) && !self.rife2x && !self.camera_rife;
                let bank = if want_camflow {
                    self.ensure_nn_bank(ctx)
                } else {
                    None
                };
                let (device, decoded, diff_only) = (
                    ctx.clone(),
                    model.map(GpuFrame::extent),
                    self.rife2x || self.camera_rife,
                );
                let build = std::thread::spawn(move || {
                    let mut motion = if diff_only {
                        Motion::new_diff_only(&device, size.0, size.1)?
                    } else {
                        Motion::new_with_options(
                            &device,
                            size.0,
                            size.1,
                            source_ns,
                            want_camflow,
                            bank,
                        )?
                    };
                    motion.prepare(ten, decoded)?;
                    Ok(motion)
                });
                self.building = Some((build, size, diff_only));
                self.device = Some(ctx.clone());
            }
            // Not built yet: this frame is fed once it is.
            self.fed_ns = before_ns;
            return Ok(());
        } else if let Some(motion) = self.motion.as_mut() {
            motion.retarget_like(ten, model)?;
        }
        // Pictures decoded on the processor (10-bit H.264) are copied to the device once.
        let frame = match next {
            Frame::Gpu(g) => g.clone(),
            Frame::Cpu(c) => {
                let motion = self.motion.as_mut().unwrap();
                copy_of(&mut self.copies, c.identity(), || motion.upload(c))?
            }
        };
        let mut pic = Pic::new(frame, ns);
        pic.before_ns = before_ns.filter(|&b| b < ns);
        let Some(a) = self.pics.back() else {
            self.path.push(pic.ns, None);
            self.pics.push_back(pic);
            return Ok(());
        };
        let detail = self.analysis_detail();
        let motion = self.motion.as_mut().unwrap();
        if self.rife2x {
            motion.begin_diff(&a.frame, &pic.frame)?;
        } else {
            motion.begin_with_detail(&a.frame, &pic.frame, detail)?;
        }
        self.next_begin = if self.rife2x {
            self.pumps
        } else {
            self.pumps + lookahead_gap(self.pics.len(), interval_ns)
        };
        self.flight = Some(pic);
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AheadPick {
    Pic { index: usize, use_shown: bool },
    Upcoming(usize),
}

/// The picture of the chain (`pics[i]`) on screen, when the chain is what to offer: `next` is the
/// decoded picture that follows the screen's, `own` whether the screen shows the file's picture as
/// decoded. At a frame boundary that can be `pics[1]` while the instant is still before it. In
/// Camera any picture the analysis knows goes on in the chain; otherwise only one already saved.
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

/// What to restore ahead of `pics[at]`, the picture on screen (`own`: drawn as decoded).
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
        // The name a run already has; else the file's own for a picture that follows one drawn
        // as decoded, and the camera copy's for one that follows an in-between.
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

#[allow(clippy::too_many_arguments)]
fn next_ahead_from_pics<'a>(
    pics: &VecDeque<Pic>,
    upcoming: impl Iterator<Item = &'a Frame>,
    time_base: rpv_core::Rational,
    (at, own): (usize, bool),
    camera: bool,
    t_ns: i64,
    interval_ns: u64,
    slices: usize,
    saved_ids: [Option<u64>; 2],
    tracked_id: Option<u64>,
) -> Option<NextAhead<'a>> {
    let meta: Vec<(i64, u64, Option<u64>, bool)> = pics
        .iter()
        .take(at + 3)
        .map(|p| {
            (
                p.ns,
                p.frame.identity(),
                p.shown.as_ref().map(GpuFrame::identity),
                p.tried,
            )
        })
        .collect();
    let b_ns = pics.get(at + 1).map_or(t_ns, |b| b.ns);
    let up: Vec<&'a Frame> = upcoming.take(4).collect();
    let upcoming_after_b = up.iter().enumerate().find_map(|(i, f)| {
        let ns = (seconds(f.pts(), time_base) * 1e9).round() as i64;
        (ns > b_ns).then_some((i, ns))
    });
    match pick_ahead_target(
        &meta,
        upcoming_after_b,
        (at, own),
        camera,
        t_ns,
        interval_ns,
        slices,
        saved_ids,
        tracked_id,
    )? {
        AheadPick::Pic { index, use_shown } => {
            let p = &pics[index];
            Some(NextAhead::OwnedGpu {
                frame: Frame::Gpu(match &p.shown {
                    Some(blend) if use_shown => blend.clone(),
                    _ => p.frame.clone(),
                }),
                raw: p.frame.identity(),
            })
        }
        AheadPick::Upcoming(i) => Some(NextAhead::Borrowed(up[i])),
    }
}

/// The picture to blend next, if any: not tried yet, and either its pair `(j + 1, j + 2)` is
/// known (`links[j + 1]`), or `links[j]` is a cut or still so no picture after it enters, or
/// `deadline` is true and it is `j == 1` (the real presentation deadline / EOF). Picture 0 is
/// on screen or about to be, and its texture must not change: never. `tried[i]` and `links[i]` as
/// in `Interp::pics` and `Interp::links`.
fn blend_target(tried: &[bool], links: &[Option<[f32; 2]>], deadline: bool) -> Option<usize> {
    let waits_for_nothing = |j: usize| {
        links
            .get(j)
            .is_some_and(|l| l.is_none_or(|g| g[0].hypot(g[1]) < STILL))
    };
    (1..tried.len()).find(|&j| {
        !tried[j] && ((deadline && j == 1) || links.len() > j + 1 || waits_for_nothing(j))
    })
}

/// Mean luma difference (1/255 units) above which a pair gets no invented picture in "rife2x": a
/// change of scene the cut verdict let through. 0.15 of the range, as `rife2x.py`; step 5b
/// calibrates it against the pairs that script kept on the proof clips.
/// Device copies of processor pictures kept at once: the read-ahead and the picture on screen.
const COPIES: usize = 8;

/// The device copy of the processor picture `id`: the one in `copies`, or `upload`'s, kept there.
/// One upload per identity, whoever asks first (the analysis, the screen, a "rife2x" run).
fn copy_of<T: Clone, E>(
    copies: &mut VecDeque<(u64, T)>,
    id: u64,
    upload: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    if let Some((_, frame)) = copies.iter().find(|(i, _)| *i == id) {
        return Ok(frame.clone());
    }
    let frame = upload()?;
    if copies.len() >= COPIES {
        copies.pop_front();
    }
    copies.push_back((id, frame.clone()));
    Ok(frame)
}

/// "rife2x": whether the pair the rule names (the file frame right before `b`, `b`) is the
/// scheduler's: `b` is the first frame ahead of `on_screen` past the repeats of its drawing.
pub fn rule_pair_2x(
    on_screen: u64,
    ahead: [Option<u64>; 3],
    ahead_kind: [Option<crate::neural_slices::PairKind>; 3],
    b: Option<u64>,
) -> bool {
    b.is_some() && crate::neural_slices::shown_pair(on_screen, ahead, ahead_kind).map(|p| p.1) == b
}

/// "rife2x": the rule's want for the scheduler's pair. The player picks the file frame half a
/// refresh ahead of the instant the rule reads, so at a frame boundary the file frame on screen
/// can already be `b` (`pics[1]`) while the instant is still before it: the pair the rule names
/// is then not the scheduler's ([`rule_pair_2x`]), and that refresh shows the file frame on
/// screen, asking for no invented picture.
pub fn pair_2x(want: Want2x, rule_pair: bool) -> Want2x {
    match want {
        Want2x::Invented(_) if !rule_pair => Want2x::Stored(Kind::Source),
        w => w,
    }
}

/// The mean luma difference above which a pair is a change of scene and gets no invented picture.
/// The prototype's limit is 0.15 of full-range grey; the player's mean difference is on
/// limited-range luma, measured ratio 1.167 to 1.169 (about 255/219) on 2245 pairs of two files
/// (`s5n`), so the matching value is 32.7.
pub const SCENE_CHANGE_DIFF: f32 = 32.7;

/// The two distinct pictures around an instant in "rife2x", on the timeline the player shows
/// (repeated pictures of 29.97 fps animation already removed and the rest evened by `cadence`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span2x {
    pub a_ns: i64,
    pub b_ns: i64,
    /// The file frame right before `b`: `a`, or the last repeat of a drawing held over it.
    pub before_b_ns: i64,
    /// The pair's analysis; `None` across a cut.
    pub pair: Option<PairStats>,
}

/// What the "rife2x" rule wants at an instant, before the network's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want2x {
    /// The stored picture (`a`, or the player's own while held), told as this kind.
    Stored(Kind),
    /// The picture the network invented between the file frame before `b` and `b`, at this many
    /// eighths of the way.
    Invented(u32),
}

/// "rife2x" at one refresh: whether the invented picture is shown, and the kind, from the rule's
/// want, whether the scheduler adopted the invented picture, and whether the pair it adopted is
/// the rule's (the frame after the one on screen is `pics[1]`).
pub fn shown_2x(want: Want2x, adopted: bool, rule_pair: bool) -> (bool, Kind) {
    let (pick, kind) = want.settle(adopted && rule_pair);
    (pick == Pick2x::Invented, kind)
}

/// The picture shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick2x {
    Stored,
    Invented,
}

impl Want2x {
    /// The picture and kind once the network says whether the invented picture is ready: never
    /// waited for, a late one shows the stored picture.
    pub fn settle(self, invented_ready: bool) -> (Pick2x, Kind) {
        match self {
            Want2x::Stored(kind) => (Pick2x::Stored, kind),
            Want2x::Invented(_) if invented_ready => (Pick2x::Invented, Kind::Interp),
            Want2x::Invented(_) => (Pick2x::Stored, Kind::LatePair),
        }
    }
    /// The wanted instant, in eighths, when the invented picture is wanted.
    pub fn instant(self) -> Option<u32> {
        match self {
            Want2x::Invented(k) => Some(k),
            Want2x::Stored(_) => None,
        }
    }
    /// The want when every pair invents only its middle instant: a held drawing's pair shows it
    /// over the last half of the pose, its first quarter of the pose before it stays stored.
    pub fn middle_only(self) -> Want2x {
        match self {
            Want2x::Invented(k) if k < 4 => Want2x::Stored(Kind::Source),
            Want2x::Invented(_) => Want2x::Invented(4),
            w => w,
        }
    }
}

/// The "rife2x" rule: the refresh at `t_ns` shows the invented picture at the middle when
/// `b - d/2 <= t < b`, `d` the time from the file frame before `b` to `b`, else `a` as stored.
/// When `a` is held on twos or threes the motion spreads over the whole pose `P = b - a`: from
/// `a + P/4` the picture `2 floor(4 (t - a) / P)` eighths of the way from `a` to `b`. A
/// cut, a repeated pair or a change of scene ([`SCENE_CHANGE_DIFF`]) gets none. No gap limit, no
/// camera shift, no blend. `held`: paused or starting, the player's own picture. `repeats` as in
/// [`decide`] when there is no span.
pub fn want_2x(span: Option<Span2x>, repeats: bool, t_ns: i64, held: bool) -> Want2x {
    if held {
        return Want2x::Stored(Kind::HoldOff);
    }
    let Some(s) = span else {
        return Want2x::Stored(if repeats {
            Kind::HoldDup
        } else {
            Kind::LatePair
        });
    };
    if t_ns < s.a_ns {
        return Want2x::Stored(Kind::Source);
    }
    let Some(stats) = s.pair else {
        return Want2x::Stored(Kind::HoldCut);
    };
    match stats.verdict() {
        PairVerdict::Cut => return Want2x::Stored(Kind::HoldCut),
        PairVerdict::Duplicate => return Want2x::Stored(Kind::HoldDup),
        PairVerdict::Motion => {}
    }
    if stats.diff_mean > SCENE_CHANGE_DIFF {
        return Want2x::Stored(Kind::HoldCut);
    }
    // A drawing held on twos or threes: the invented pictures cover the last three quarters of
    // the pose, so the motion spreads over it instead of landing in the last half frame. Held
    // longer, it is a pause, not a cadence: the last half frame, as for a pair without repeats.
    let step = s.b_ns - s.before_b_ns;
    let pose = s.b_ns - s.a_ns;
    let held_on = if step > 0 {
        (pose + step / 2) / step
    } else {
        0
    };
    if t_ns >= s.b_ns {
        return Want2x::Stored(Kind::Source);
    }
    if (2..=3).contains(&held_on) {
        let quarter = 4 * (t_ns - s.a_ns) / pose;
        return if quarter >= 1 {
            Want2x::Invented(2 * quarter.min(3) as u32)
        } else {
            Want2x::Stored(Kind::Source)
        };
    }
    // b - step/2 <= t, in whole nanoseconds
    if step > 0 && 2 * (s.b_ns - t_ns) <= step {
        Want2x::Invented(4)
    } else {
        Want2x::Stored(Kind::Source)
    }
}

/// The decision for the instant `t_ns` between the distinct pictures of `span` (their times and
/// the camera motion of their pair, `None` across a cut).
fn decide(
    mode: Mode,
    path: &CameraPath,
    span: Option<(i64, i64, Option<[f32; 2]>)>,
    repeats: bool,
    t_ns: i64,
    scaler_moves: bool,
    _camflow: bool,
) -> Choice {
    let Some((a, b, link)) = span else {
        return Choice::Hold(if repeats {
            Kind::HoldDup
        } else {
            Kind::LatePair
        });
    };
    if t_ns < a {
        return Choice::Hold(Kind::Source);
    }
    let Some(global) = link else {
        return Choice::Hold(Kind::HoldCut);
    };
    // A pinned shot is the file's own frame, moved onto the lock by the scaler
    // (`Interp::lock_shift`): nothing is built, so nothing can step between built and drawn.
    // A scaler that cannot move it (an axis at its own size) leaves the shot to the synthesis.
    if mode != Mode::All && scaler_moves && path.pinned(a, Some(b)) {
        return Choice::Hold(Kind::Source);
    }
    // Drawn pictures keep a shake as drawn; filmed ones (all) have it evened with the camera.
    let keep_shake = mode != Mode::All;
    let still = |v: [f32; 2]| v[0].hypot(v[1]) < STILL;
    // A held frame is drawn on its own lock offset, where the scaler can move it: only the rest
    // tells a built picture from the held one.
    let rest = |v: [f32; 2]| {
        if !scaler_moves {
            return v;
        }
        let l = path.offset(a);
        [v[0] - l[0], v[1] - l[1]]
    };
    // A standing camera moves even a still pair onto its one position: only a correction too small
    // to see shows the held frame, or the two would alternate in steps of up to `STILL`.
    let stands = path.stands(a);
    let settled = |v: [f32; 2]| v[0].hypot(v[1]) < if stands { SETTLED } else { STILL };
    // Three frames at 24000/1001 fps span 125.125 ms, alternating 125 and 126 in millisecond files.
    if b - a > GAP_NS
        && !(mode == Mode::Camera && b - a <= GAP_NS + 1_000_000 && path.on_threes(a, b))
    {
        if mode == Mode::Camera {
            return Choice::Hold(Kind::HoldGap);
        }
        let shift = path.shift(a, b, a, keep_shake);
        if stands && !path.brief(a) && !settled(rest(shift)) {
            return Choice::Between { alpha: 0.0, shift };
        }
        return Choice::Hold(Kind::HoldGap);
    }
    // Drawings swapped every few pictures: all of them as drawn, not a glide between some.
    if path.brief(a) {
        return Choice::Hold(Kind::HoldCut);
    }
    if mode == Mode::Steady {
        // The picture at its own instant, moved to where the even path is then.
        let shift = path.shift(a, b, a, keep_shake);
        if still(global) && settled(rest(shift)) {
            return Choice::Hold(Kind::Source);
        }
        return Choice::Between { alpha: 0.0, shift };
    }
    if mode == Mode::Camera {
        if still(global) {
            return Choice::Hold(Kind::Source);
        }
        let alpha = (t_ns - a) as f64 / (b - a) as f64;
        return Choice::Between {
            alpha: ((alpha * 4096.0).round() / 4096.0) as f32,
            shift: [0.0, 0.0],
        };
    }
    let shift = path.shift(a, b, t_ns, keep_shake);
    let alpha = (t_ns - a) as f64 / (b - a) as f64;
    Choice::Between {
        alpha: ((alpha * 4096.0).round() / 4096.0) as f32,
        shift,
    }
}

/// Returns the cached `CameraRifeSynth` when a reuse refresh keeps it on screen
/// (including after `SharedRife` has already handed over to the next pair), while
/// still blocking reuse on cuts, duplicates, and confirmed non-panning new pairs.
#[allow(clippy::too_many_arguments)]
fn camera_rife_try_reuse(
    last: Option<&(CameraRifeSynth, u64, (f32, [f32; 2]))>,
    pair_a: u64,
    built_ago: Option<u64>,
    cur_stride: u64,
    is_cut: bool,
    is_dup: bool,
    rep_ready: bool,
    is_pan: bool,
) -> Option<(CameraRifeSynth, (f32, [f32; 2]))> {
    if is_cut || is_dup {
        return None;
    }
    let (last_cs, last_pair, step) = last?;
    let same_pair = *last_pair == pair_a;
    if same_pair && reuses(Mode::Camera, true, built_ago, cur_stride) {
        return Some((last_cs.clone(), *step));
    }
    if !same_pair && (!rep_ready || is_pan) && reuses(Mode::Camera, false, built_ago, cur_stride) {
        return Some((last_cs.clone(), *step));
    }
    None
}

/// Refreshes each built picture must stay on screen: the synthesis, the draw of the new picture
/// (`picture_ns`, the image graph) and the network slice each of those refreshes sends
/// (`slice_ns`) fit together in [`UP_SHARE`] of them, all on the same card. A picture built on
/// every refresh the card cannot draw lands late every other refresh. Before the draw was
/// measured, the synthesis alone in half a refresh.
fn stride(
    pixels: f64,
    picture_ns: Option<u64>,
    synth_ns: Option<u64>,
    slice_ns: u64,
    interval_ns: u64,
) -> u64 {
    let refresh = interval_ns as f64;
    // The room a refresh leaves beside its slice; a slice that fills it is the network's problem
    // (it is judged too slow elsewhere): a tenth of a refresh still bounds the stride.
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
    last_active_at: Option<std::time::Instant>,
}

impl Stride {
    fn note_reset(&mut self) {
        self.floor = self.floor.max(2);
        self.floor_ns = 500_000_000;
        self.paused_held_ns = 0;
        self.last_active_at = None;
    }

    fn note_idle_gap(&mut self, gap_ns: u64) {
        if gap_ns >= 1_000_000_000 {
            self.floor = self.floor.max(2);
            self.floor_ns = 500_000_000;
        }
    }

    fn note_hold(&mut self, interval_ns: u64) {
        self.paused_held_ns = self.paused_held_ns.saturating_add(interval_ns);
        if self.paused_held_ns >= 1_000_000_000 {
            self.floor = self.floor.max(2);
            self.floor_ns = 500_000_000;
        }
    }

    fn next_camera_rife(&mut self, fits: u64, min_floor: u64, interval_ns: u64) -> u64 {
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_active_at {
            let gap_ns = now
                .saturating_duration_since(prev)
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            self.note_idle_gap(gap_ns);
        }
        self.last_active_at = Some(now);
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

/// Whether a refresh shows the last built picture again: steady keeps one per source picture;
/// the others build every `stride` refreshes, across a change of pair too (the last one built is
/// the newest instant there is), never after a refresh that showed something else.
fn reuses(mode: Mode, same_pair: bool, built_ago: Option<u64>, stride: u64) -> bool {
    if mode == Mode::Steady {
        return same_pair;
    }
    built_ago.is_some_and(|n| n < stride)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The scaler moving held frames, as on every output that resamples both axes.
    fn decide(
        mode: Mode,
        path: &CameraPath,
        span: Option<(i64, i64, Option<[f32; 2]>)>,
        repeats: bool,
        t_ns: i64,
    ) -> Choice {
        super::decide(mode, path, span, repeats, t_ns, true, false)
    }

    /// Pedro's 720p anime with the whole image graph on a 165 Hz screen: a new picture's draw took
    /// 8.8 ms on the card for a 6.06 ms refresh. Building one per refresh (stride 1) landed every
    /// other picture a refresh late; at most one draw per two refreshes fits.
    #[test]
    fn pictures_the_card_cannot_draw_per_refresh_are_built_every_other_one() {
        let refresh = 6_060_606;
        let pixels = 1280.0 * 720.0;
        assert_eq!(stride(pixels, None, None, 0, refresh), 1);
        assert_eq!(stride(pixels, Some(2_000_000), None, 0, refresh), 1);
        let s = stride(pixels, Some(8_800_000), None, 0, refresh);
        assert_eq!(s, 2);
        // The synthesis (~0.17 ms at 720p) and the network slice count with the graph: 0.17 + 4 +
        // 1 ms fits 0.95 of a 6.06 ms refresh, 0.17 + 4 + 1.7 ms does not; at 1080p (21 ms graph,
        // ~0.37 ms synth), 4 refreshes fit 21.37 ms without slice and 6 fit with a 2 ms slice.
        assert_eq!(stride(pixels, Some(4_000_000), None, 0, refresh), 1);
        assert_eq!(stride(pixels, Some(4_000_000), None, 1_000_000, refresh), 1);
        assert_eq!(stride(pixels, Some(4_000_000), None, 1_700_000, refresh), 2);
        let hd = 1920.0 * 1080.0;
        assert_eq!(stride(hd, Some(21_000_000), None, 0, refresh), 4);
        assert_eq!(stride(hd, Some(21_000_000), None, 2_000_000, refresh), 6);
        // Measured 4K canvas synthesis overrides source-pixel heuristic when available.
        assert_eq!(
            stride(hd, Some(200_000), Some(18_000_000), 0, 16_666_667),
            2
        );
        // A run of refreshes in camera mode, the pair changing on the fourth: no two builds in a
        // row, a change of pair included, and a hold in between starts over with a build.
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
        // A cost at the edge: a longer stride at once, a shorter one only after a second of
        // fitting without a break (a cold start's stride of 3 comes back to 2).
        let (mut st, ms10) = (Stride::default(), 10_000_000);
        assert_eq!(st.next(3, ms10), 3);
        for _ in 0..50 {
            assert_eq!(st.next(2, ms10), 3);
        }
        assert_eq!(st.next(3, ms10), 3);
        for _ in 0..99 {
            assert_eq!(st.next(2, ms10), 3);
        }
        assert_eq!(st.next(2, ms10), 2);
        assert_eq!(st.next(4, ms10), 4);
        // Steady still keeps one picture per source picture.
        assert!(reuses(Mode::Steady, true, None, 1));
        assert!(!reuses(Mode::Steady, false, Some(0), 4));
    }

    #[test]
    fn camera_rife_cold_gpu_guard_and_floor() {
        let ms10 = 10_000_000;
        let mut st = Stride::default();
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
        // Pause >= 1.0 s triggers cold-GPU floor >= 2 for 500 ms.
        for _ in 0..100 {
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
        let ms10 = 10_000_000;
        let mut st = Stride::default();
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
        // Zero note_hold calls (hold_still pause): wall-clock idle gap >= 1.0 s triggers floor >= 2 for 500 ms.
        st.note_idle_gap(2_000_000_000);
        assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        for _ in 0..48 {
            assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        }
        assert_eq!(st.next_camera_rife(1, 1, ms10), 2);
        for _ in 0..100 {
            st.next_camera_rife(1, 1, ms10);
        }
        assert_eq!(st.next_camera_rife(1, 1, ms10), 1);
    }

    #[test]
    fn camera_rife_stride_non_oscillating_when_sliced() {
        let refresh = 6_060_606;
        let hd = 1920.0 * 1080.0;
        // Unsliced synth (2.4 ms) fits in room = 0.95*6.06 - 2.6 = 3.16 ms -> stride 1.
        // Sliced eff_synth (2.4 ms half2 + 1.0 ms half1 floor = 3.4 ms) exceeds room 3.16 ms -> stride 2.
        let slice_ns = 2_600_000;
        let s_unsliced = stride(hd, Some(3_000_000), Some(2_400_000), slice_ns, refresh);
        let s_sliced = stride(hd, Some(3_000_000), Some(2_400_000 + 1_000_000), slice_ns, refresh);
        assert_eq!(s_unsliced, 1);
        assert!(s_sliced >= 2, "expected sliced eff_synth estimate to hold stride >= 2, got {s_sliced}");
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
        let cached = CameraRifeSynth {
            id: 777,
            pts: 10,
            pair: (100, 101),
            t: 0.25,
            stride: 2,
            is_pan: true,
            run: 3,
        };
        let last = Some((cached, 100u64, (0.25f32, [0.0f32, 0.0f32])));
        // Same pair at stride 2 with built_ago=1 reuses even after handover dropped pair_ready/is_pan.
        let got = camera_rife_try_reuse(last.as_ref(), 100, Some(1), 2, false, false, false, false);
        assert_eq!(got.map(|(c, _)| c.id), Some(777));
        // Confirmed cut or duplicate never reuses the cached synthesis.
        assert!(camera_rife_try_reuse(last.as_ref(), 100, Some(1), 2, true, false, false, false).is_none());
        assert!(camera_rife_try_reuse(last.as_ref(), 100, Some(1), 2, false, true, false, false).is_none());
        // Cross-pair reuse blocks a confirmed non-panning new pair, allows pending rep_ready=false.
        assert!(camera_rife_try_reuse(last.as_ref(), 101, Some(1), 2, false, false, true, false).is_none());
        assert_eq!(
            camera_rife_try_reuse(last.as_ref(), 101, Some(1), 2, false, false, false, false)
                .map(|(c, _)| c.id),
            Some(777)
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
        for v in b.iter_mut().take(512) {
            *v = 103;
        }
        assert!(!cpu_frames_duplicate(&a, &b));
    }

    #[test]
    fn target_for_image_allows_camera_on_original() {
        use crate::stats::QualityOff;
        let off = QualityOff::Setting;
        assert_eq!(Target::for_image(Mode::Camera, None, true), Ok(Target::Canvas));
        assert_eq!(Target::for_image(Mode::Camera, Some(&off), true), Ok(Target::Video));
        assert!(Target::for_image(Mode::All, Some(&off), true).is_err());
        assert!(Target::for_image(Mode::Camera, Some(&off), false).is_err());
    }

    const STEP: i64 = 41_708_333;

    /// Distinct pictures known after the one decided (the path's look-ahead).
    const AHEAD_TEST: usize = 4;

    fn path(steps: &[(i64, Option<[f32; 2]>)]) -> CameraPath {
        let mut p = CameraPath::default();
        for &(t, s) in steps {
            p.push(t, s);
        }
        p
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("camera"), Some(Mode::Camera));
        assert_eq!(Mode::parse("all"), Some(Mode::All));
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse("steady"), Some(Mode::Steady));
        assert_eq!(Mode::parse("on"), None);
        for m in [Mode::Off, Mode::Steady, Mode::Camera, Mode::All] {
            assert_eq!(Mode::parse(m.name()), Some(m));
        }
    }

    #[test]
    fn steady_shows_each_picture_whole_on_the_even_path() {
        // Uneven steps 2.35, 2.35, 3.15, 4.75: each picture moves onto the line through them.
        let cadence = [2.35f32, 2.35, 3.15, 4.75];
        let mut p = CameraPath::default();
        let mut pos = vec![0.0f64];
        p.push(0, None);
        for k in 1..=24 {
            let s = cadence[(k - 1) % 4];
            pos.push(pos[k - 1] + f64::from(s));
            p.push(k as i64 * STEP, Some([0.0, s]));
        }
        let shown: Vec<f64> = (8..16)
            .map(|k| {
                let (a, b) = (k as i64 * STEP, (k as i64 + 1) * STEP);
                let span = Some((a, b, Some([0.0, cadence[k % 4]])));
                // Every refresh of the picture gets the same place: the picture at its own instant.
                let at = |t| decide(Mode::Steady, &p, span, false, t);
                let Choice::Between { alpha, shift } = at(a + STEP / 2) else {
                    panic!()
                };
                assert_eq!(at(a + 1), Choice::Between { alpha, shift });
                assert_eq!(alpha, 0.0);
                pos[k] + f64::from(shift[1])
            })
            .collect();
        let steps: Vec<f64> = shown.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = steps.iter().sum::<f64>() / steps.len() as f64;
        let spread = steps.iter().map(|d| (d - mean).abs()).fold(0.0, f64::max) / mean;
        // The file's own steps swing from 0.74 to 1.5 times their mean.
        assert!(spread <= 0.1, "steps {steps:?}");
        // A still camera shows the real picture, as in camera mode.
        let still = path(&[(0, None), (STEP, Some([0.1, 0.0]))]);
        let span = Some((0, STEP, Some([0.1, 0.0])));
        assert_eq!(
            decide(Mode::Steady, &still, span, false, 1),
            Choice::Hold(Kind::Source)
        );
    }

    /// A standing camera (a float drawn over a still shot) shows the file's own frames, moved onto
    /// its one position by the scaler: nothing is built, so the picture never alternates between
    /// drawn and built.
    #[test]
    fn a_pinned_shot_holds_the_file_frame_on_the_lock() {
        // Picture 6 dips 0.6 px; the next distinct picture comes `gap` pictures later.
        let dip = |gap: i64| {
            let mut steps = vec![(0, None)];
            for k in 1..6 {
                steps.push((k * STEP, Some([0.0, 0.0])));
            }
            steps.push((6 * STEP, Some([0.0, -0.6])));
            steps.push(((6 + gap) * STEP, Some([0.0, 0.6])));
            for k in 7 + gap..12 + gap {
                steps.push((k * STEP, Some([0.0, 0.0])));
            }
            path(&steps)
        };
        let p = dip(1);
        assert!(p.pinned(6 * STEP, Some(7 * STEP)));
        // The dipped picture is the file's, moved back by the lock.
        assert!((p.offset(6 * STEP)[1] - 0.6).abs() < 1e-3);
        for (a, t) in [(6, 6 * STEP + 1), (2, 2 * STEP + 1)] {
            let span = Some((a * STEP, (a + 1) * STEP, Some([0.0, 0.0])));
            for mode in [Mode::Camera, Mode::Steady] {
                assert_eq!(decide(mode, &p, span, false, t), Choice::Hold(Kind::Source));
            }
        }
        // The dip held for longer than the glide reaches.
        let p = dip(4);
        let span = Some((6 * STEP, 10 * STEP, Some([0.0, 0.0])));
        assert_eq!(
            decide(Mode::Camera, &p, span, false, 7 * STEP),
            Choice::Hold(Kind::Source)
        );
        // All holds the gap's frame too: the lock moves it, nothing is left to build.
        assert_eq!(
            decide(Mode::All, &p, span, false, 7 * STEP),
            Choice::Hold(Kind::HoldGap)
        );
        // A scaler that cannot move the frame (an axis at its own size): Steady and All build it;
        // Camera no longer applies parabola shifts across a 4-frame gap.
        for mode in [Mode::Steady, Mode::All] {
            let built = super::decide(mode, &p, span, false, 7 * STEP, false, false);
            assert!(
                matches!(built, Choice::Between { .. }),
                "{mode:?} {built:?}"
            );
        }
        assert_eq!(
            super::decide(Mode::Camera, &p, span, false, 7 * STEP, false, false),
            Choice::Hold(Kind::HoldGap)
        );
    }

    /// Through arming, pinning, a pan that lets go, the hand-back and the relock, a held frame
    /// (moved by the lock alone) is never further from the even path than a built picture would be:
    /// the choice between them judges what only a built picture adds, not the lock's share.
    #[test]
    fn a_held_frame_stays_on_the_even_path_through_the_lock() {
        let (mut held, mut built, mut seen) = (0, 0, std::collections::HashSet::new());
        let mut cancel = 0;
        // A float of `float` px inside the radius, held by the lock and handed back once a pan of
        // `pan` and `other` px per picture lets go: smooth, drawn on twos, or so slow and uneven that
        // its pairs count as still while the even path corrects them against the hand-back.
        for float in (10..34).map(|f| f as f32 * 0.05) {
            for (pan, other) in [
                (0.5, 0.5),
                (0.6, 0.0),
                (0.9, 0.0),
                (1.2, 0.0),
                (0.25, 0.05),
                (0.28, 0.1),
            ] {
                let mut steps: Vec<(i64, Option<[f32; 2]>)> = vec![(0, None)];
                let mut step = |k: i64, s: [f32; 2]| steps.push((k * STEP, Some(s)));
                for k in 1..6 {
                    step(k, [0.0, 0.0]);
                }
                step(6, [0.0, -0.6]);
                step(7, [0.0, 0.6]);
                for k in 8..14 {
                    step(k, [0.0, if k == 10 { float } else { 0.0 }]);
                }
                for k in 14..40 {
                    step(k, [0.0, if k % 2 == 1 { other } else { pan }]);
                }
                for k in 40..80 {
                    step(k, [0.04 * ((k % 3) as f32 - 1.0), 0.0]);
                }
                // Where each picture's content is drawn in the file.
                let mut pos = vec![[0.0f32; 2]];
                for w in steps.windows(2) {
                    let (last, s) = (pos[pos.len() - 1], w[1].1.unwrap());
                    pos.push([last[0] + s[0], last[1] + s[1]]);
                }
                let mut p = CameraPath::default();
                for i in 0..steps.len() {
                    p.push(steps[i].0, steps[i].1);
                    let Some(j) = i.checked_sub(AHEAD_TEST + 1) else {
                        continue;
                    };
                    let (a, b) = (steps[j].0, steps[j + 1].0);
                    seen.insert(p.stands(a) as u8 + 2 * p.pinned(a, None) as u8);
                    for mode in [Mode::Steady] {
                        for t in [a, a + STEP / 3, a + 2 * STEP / 3] {
                            let t = if mode == Mode::Steady { a } else { t };
                            let span = Some((a, b, steps[j + 1].1));
                            // The hand-back cancelling the even path: the whole shift looks
                            // settled, yet a held frame would sit the lock's share away.
                            let (sh, l) = (p.shift(a, b, t, true), p.offset(a));
                            let g = steps[j + 1].1.unwrap_or_default();
                            if p.stands(a)
                                && g[0].hypot(g[1]) < STILL
                                && sh[0].hypot(sh[1]) < SETTLED
                                && (sh[0] - l[0]).hypot(sh[1] - l[1]) >= SETTLED
                            {
                                cancel += 1;
                                assert_ne!(
                                    decide(mode, &p, span, false, t),
                                    Choice::Hold(Kind::Source)
                                );
                            }
                            match decide(mode, &p, span, false, t) {
                                Choice::Hold(Kind::Source) => {
                                    held += 1;
                                    // The held frame's content against the even path's at `t`.
                                    let alpha =
                                        ((t - a) as f32 / STEP as f32 * 4096.0).round() / 4096.0;
                                    let (o, even) = (p.offset(a), p.shift(a, b, t, true));
                                    let shown = [0, 1].map(|k| pos[j][k] + o[k]);
                                    let even = [0, 1].map(|k| {
                                        pos[j][k] + alpha * (pos[j + 1][k] - pos[j][k]) + even[k]
                                    });
                                    let off = (shown[0] - even[0]).hypot(shown[1] - even[1]);
                                    // A still pair held moves less than STILL within; at the
                                    // pair's own instant, or pinned, only the lock is left.
                                    let bound = if p.pinned(a, Some(b)) {
                                        1e-3
                                    } else if t == a && p.stands(a) {
                                        SETTLED
                                    } else {
                                        STILL
                                    };
                                    assert!(
                                        off < bound + 1e-4,
                                        "{float} {pan} {mode:?} at {}: {shown:?} vs {even:?}",
                                        a / STEP
                                    );
                                }
                                Choice::Between { .. } => built += 1,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        // Pinned, handing back, and free were all crossed.
        assert!(
            seen.contains(&3) && seen.contains(&1) && seen.contains(&0),
            "{seen:?}"
        );
        assert!(
            held > 0 && built > 0 && cancel > 0,
            "{held} {built} {cancel}"
        );
    }

    #[test]
    fn without_a_next_picture_the_instant_holds() {
        let p = CameraPath::default();
        assert_eq!(
            decide(Mode::Camera, &p, None, false, 0),
            Choice::Hold(Kind::LatePair)
        );
        assert_eq!(
            decide(Mode::Camera, &p, None, true, 0),
            Choice::Hold(Kind::HoldDup)
        );
    }

    #[test]
    fn camera_at_24p_keeps_even_threes_across_millisecond_rounding() {
        let step = [4.0, 0.0];
        let at = |mode, camflow, repeats: &[i64], end: i64| {
            let mut p = CameraPath::default();
            p.push(0, None);
            for &t in repeats {
                p.push_repeat(t, [0.0; 2]);
            }
            p.push(end, Some(step));
            super::decide(
                mode,
                &p,
                Some((0, end, Some(step))),
                false,
                end / 2,
                true,
                camflow,
            )
        };
        for (repeats, end) in [
            ([42_000_000, 84_000_000], 126_000_000),
            ([41_000_000, 83_000_000], 126_000_000),
            ([41_708_333, 83_416_667], 125_125_000),
        ] {
            assert!(matches!(
                at(Mode::Camera, false, &repeats, end),
                Choice::Between {
                    alpha: 0.5,
                    shift: [0.0, 0.0],
                }
            ));
            assert_eq!(
                at(Mode::Steady, false, &repeats, end),
                Choice::Hold(Kind::HoldGap)
            );
            assert_eq!(
                at(Mode::All, false, &repeats, end),
                Choice::Hold(Kind::HoldGap)
            );
        }
        for repeats in [&[][..], &[42_000_000], &[30_000_000, 84_000_000]] {
            assert_eq!(
                at(Mode::Camera, false, repeats, 126_000_000),
                Choice::Hold(Kind::HoldGap)
            );
        }
    }

    #[test]
    fn camera_mode_never_applies_parabola_shift() {
        let p = path(&[
            (0, None),
            (STEP, Some([1.0, 0.0])),
            (2 * STEP, Some([4.0, 0.0])),
            (3 * STEP, Some([12.0, 0.0])),
            (4 * STEP, Some([24.0, 0.0])),
        ]);
        let span = Some((STEP, 2 * STEP, Some([4.0, 0.0])));
        let mid = STEP + STEP / 2;
        assert_ne!(p.shift(STEP, 2 * STEP, mid, true), [0.0, 0.0]);
        assert!(matches!(
            decide(Mode::Camera, &p, span, false, mid),
            Choice::Between {
                alpha: 0.5,
                shift: [0.0, 0.0],
            }
        ));
        let Choice::Between { shift, .. } = decide(Mode::All, &p, span, false, mid) else {
            panic!("expected Mode::All Between")
        };
        assert!(shift[0].hypot(shift[1]) > 0.01);
    }

    #[test]
    fn cuts_long_gaps_and_a_still_camera_show_the_real_picture() {
        let p = path(&[(0, None), (STEP, Some([4.0, 0.0])), (2 * STEP, None)]);
        let d = |span, t| decide(Mode::Camera, &p, Some(span), false, t);
        assert_eq!(
            d((STEP, 2 * STEP, None), STEP + 1),
            Choice::Hold(Kind::HoldCut)
        );
        // Drawn on threes at 24 frames/s (125 ms) is still interpolated; one more frame is not.
        let three = 125_125_000;
        assert_eq!(
            d((0, 4 * STEP, Some([4.0, 0.0])), STEP),
            Choice::Hold(Kind::HoldGap)
        );
        let open = path(&[(0, None), (STEP, Some([4.0, 0.0]))]);
        let span = Some((0, three - 125_000, Some([4.0, 0.0])));
        assert!(matches!(
            decide(Mode::Camera, &open, span, false, STEP),
            Choice::Between { .. }
        ));
        // The same pair in a shot that ended after two pictures (drawings swapped over a moving
        // camera) is shown as drawn.
        assert_eq!(
            d((0, three - 125_000, Some([4.0, 0.0])), STEP),
            Choice::Hold(Kind::HoldCut)
        );
        // A pair whose camera did not move needs nothing built in camera mode; all mode builds it.
        let still = path(&[(0, None), (STEP, Some([0.1, 0.0]))]);
        let span = Some((0, STEP, Some([0.1, 0.0])));
        assert_eq!(
            decide(Mode::Camera, &still, span, false, STEP / 2),
            Choice::Hold(Kind::Source)
        );
        assert!(matches!(
            decide(Mode::All, &still, span, false, STEP / 2),
            Choice::Between { .. }
        ));
        // Before the first picture of the span (just after a seek).
        assert_eq!(
            d((STEP, 2 * STEP, Some([4.0, 0.0])), 0),
            Choice::Hold(Kind::Source)
        );
    }

    #[test]
    fn the_instant_is_a_fraction_of_the_span_in_steps_of_1_4096() {
        let p = path(&[(0, None), (STEP, Some([4.0, 0.0]))]);
        let Choice::Between { alpha, .. } = decide(
            Mode::Camera,
            &p,
            Some((0, STEP, Some([4.0, 0.0]))),
            false,
            STEP / 3,
        ) else {
            panic!()
        };
        assert_eq!(alpha, 1365.0 / 4096.0);
    }

    /// Relative picture, offset and weight of the neighbours that are in.
    fn taken(links: &[Option<[f32; 2]>], j: usize) -> Vec<(isize, [f32; 2], f32)> {
        kernel(links, j).into_iter().filter(|k| k.2 > 0.0).collect()
    }

    #[test]
    fn contiguous_motion_blends_four_neighbours_aligned_onto_the_centre() {
        let g = [[1.0, 0.5], [2.0, -1.0], [3.0, 0.0], [4.0, 2.0], [5.0, 1.0]];
        let links: Vec<_> = g.iter().map(|&v| Some(v)).collect();
        // Centre 2: the neighbours before it are where the camera was: minus the motion to it.
        assert_eq!(
            kernel(&links, 2),
            [
                (-2, [-3.0, 0.5], 1.0),
                (-1, [-2.0, 1.0], 2.0),
                (1, [3.0, 0.0], 2.0),
                (2, [7.0, 2.0], 1.0),
            ]
        );
    }

    #[test]
    fn a_cut_next_to_the_centre_drops_that_side() {
        let mut links = vec![Some([2.0, 0.0]); 5];
        links[2] = None;
        // The cut is between 2 and 3: neither 3 nor 4 enter; both on the left do.
        let k = taken(&links, 2);
        assert_eq!(
            k.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(),
            [(-2, 1.0), (-1, 2.0)]
        );
        // The cut is between 1 and 2: the left side is out.
        links[2] = Some([2.0, 0.0]);
        links[1] = None;
        let k = taken(&links, 2);
        assert_eq!(
            k.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(),
            [(1, 2.0), (2, 1.0)]
        );
    }

    #[test]
    fn a_still_pair_blocks_like_a_cut() {
        let mut links = vec![Some([2.0, 0.0]); 5];
        links[2] = Some([0.2, 0.2]);
        assert_eq!(taken(&links, 2).len(), 2);
        // Just above the threshold it enters.
        links[2] = Some([0.3, 0.0]);
        assert_eq!(taken(&links, 2).len(), 4);
        // A pair not analysed yet is as good as a cut.
        links[3] = None;
        assert_eq!(
            taken(&links, 2).iter().map(|k| k.0).collect::<Vec<_>>(),
            [-2, -1, 1]
        );
    }

    #[test]
    fn the_ends_of_the_slice_leave_neighbours_out() {
        let links = vec![Some([2.0, 1.0]); 5];
        let rels = |j| taken(&links, j).iter().map(|k| k.0).collect::<Vec<_>>();
        assert_eq!(rels(0), [1, 2]);
        assert_eq!(rels(1), [-1, 1, 2]);
        assert_eq!(rels(4), [-2, -1, 1]);
        // The last picture of the slice (5 pairs: pictures 0 to 5), and one past it.
        assert_eq!(rels(5), [-2, -1]);
        assert_eq!(rels(6), Vec::<isize>::new());
        assert_eq!(rels(0).len() + taken(&[], 0).len(), 2);
    }

    #[test]
    fn a_cut_two_pairs_away_drops_only_the_far_neighbour() {
        let mut links = vec![Some([1.0, 0.0]); 6];
        links[0] = None;
        links[3] = None;
        // Centre 2: the pair 0-1 is a cut (picture 0 out), 1-2 is fine; to the right 2-3 is fine
        // and 3-4 is a cut (picture 4 out).
        let k = taken(&links, 2);
        assert_eq!(
            k.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(),
            [(-1, 2.0), (1, 2.0)]
        );
    }

    #[test]
    fn a_picture_is_blended_once_its_right_pairs_are_known_or_at_the_deadline() {
        let moving = |n| vec![Some([2.0, 0.0]); n];
        // Seven pictures, the first four built: the newest ones have no pairs after them yet.
        let mut tried = vec![true, true, true, true, false, false, false];
        // (a) picture 4 has pairs up to 4-5 only; 5 and 6 have none: nothing is built.
        assert_eq!(blend_target(&tried, &moving(5), false), None);
        // (b) the pair (5, 6) arrives: picture 4 is next, and only it.
        assert_eq!(blend_target(&tried, &moving(6), false), Some(4));
        tried[4] = true;
        assert_eq!(blend_target(&tried, &moving(6), false), None);
        // A cut or a still pair after the picture makes waiting pointless.
        let tried = [true, true, false, false];
        let mut links = moving(3);
        assert_eq!(blend_target(&tried, &links, false), None);
        links[2] = None;
        assert_eq!(blend_target(&tried, &links, false), Some(2));
        links[2] = Some([0.1, 0.0]);
        assert_eq!(blend_target(&tried, &links, false), Some(2));
        // (c) picture 1 waits for symmetric lookahead while deadline=false (in-flight analysis),
        // and only blends early when the real presentation deadline arrives (deadline=true).
        let tried = [false, false, false];
        assert_eq!(blend_target(&tried, &moving(2), false), None);
        assert_eq!(blend_target(&tried, &moving(2), true), Some(1));
        assert_eq!(blend_target(&tried, &moving(3), false), Some(1));
        assert_eq!(blend_target(&[false], &[], true), None);
        assert_eq!(blend_target(&[false, true], &moving(1), true), None);
        // (d) nothing is offered twice: built ones are skipped.
        assert_eq!(blend_target(&[false, true, false], &moving(2), true), None);
    }
}

#[cfg(test)]
mod rife2x_tests {
    use super::*;

    const STEP: i64 = 41_708_333;
    /// One refresh at 165 Hz.
    const REFRESH: i64 = 6_060_606;

    fn motion(diff_mean: f32) -> PairStats {
        PairStats {
            global: [2.0, 0.0],
            consistent: 0.9,
            camera: 0.5,
            diff_mean,
            diff_max: diff_mean * 2.0,
        }
    }
    fn span(a: i64, b: i64, before_b: i64, pair: Option<PairStats>) -> Option<Span2x> {
        Some(Span2x {
            a_ns: a,
            b_ns: b,
            before_b_ns: before_b,
            pair,
        })
    }
    /// The wanted picture at every 165 Hz refresh in `[from, to)`.
    fn refreshes(s: Option<Span2x>, from: i64, to: i64) -> Vec<(i64, Want2x)> {
        (0..)
            .map(|i| from + i * REFRESH)
            .take_while(|&t| t < to)
            .map(|t| (t, want_2x(s, false, t, false)))
            .collect()
    }

    #[test]
    fn one_pair_at_165_hz_shows_the_stored_half_then_the_invented_half() {
        let s = span(0, STEP, 0, Some(motion(6.0)));
        let got = refreshes(s, 0, STEP);
        assert_eq!(got.len(), 7);
        for (t, want) in &got {
            let second_half = 2 * t >= STEP;
            let expect = if second_half {
                Want2x::Invented(4)
            } else {
                Want2x::Stored(Kind::Source)
            };
            assert_eq!(*want, expect, "t = {t}");
        }
        assert_eq!(
            got.iter()
                .filter(|(_, w)| *w == Want2x::Invented(4))
                .count(),
            3
        );
        // the boundary: exactly half a frame before b is invented, a nanosecond earlier is not
        let half = STEP - STEP / 2;
        assert_eq!(want_2x(s, false, half, false), Want2x::Invented(4));
        assert_eq!(
            want_2x(s, false, half - 1, false),
            Want2x::Stored(Kind::Source)
        );
        assert_eq!(
            want_2x(s, false, half, false).settle(true),
            (Pick2x::Invented, Kind::Interp)
        );
    }

    #[test]
    fn a_cut_gets_no_invented_picture() {
        for s in [
            span(0, STEP, 0, None),
            span(
                0,
                STEP,
                0,
                Some(PairStats {
                    consistent: 0.05,
                    ..motion(20.0)
                }),
            ),
        ] {
            for (t, want) in refreshes(s, 0, STEP) {
                assert_eq!(want, Want2x::Stored(Kind::HoldCut), "t = {t}");
            }
        }
    }

    #[test]
    fn a_repeated_pair_gets_no_invented_picture() {
        let dup = PairStats {
            global: [0.0, 0.1],
            diff_mean: 0.2,
            diff_max: 1.0,
            ..motion(0.0)
        };
        assert_eq!(dup.verdict(), PairVerdict::Duplicate);
        for (t, want) in refreshes(span(0, STEP, 0, Some(dup)), 0, STEP) {
            assert_eq!(want, Want2x::Stored(Kind::HoldDup), "t = {t}");
        }
    }

    /// The instant a held drawing's pose `[0, pose)` wants at `t`: from a quarter of the pose the
    /// picture `2 floor(4 t / pose)` eighths of the way.
    fn held_instant(t: i64, pose: i64) -> Want2x {
        match 4 * t / pose {
            0 => Want2x::Stored(Kind::Source),
            q => Want2x::Invented(2 * q.min(3) as u32),
        }
    }

    #[test]
    fn a_drawing_held_on_twos_or_threes_spreads_three_instants_over_its_pose() {
        // on threes: a at 0, its repeats at 1 and 2 file frames, b at 3; the whole pose counts
        for (pose, before_b, refreshes_in) in [(3 * STEP, 2 * STEP, 21), (2 * STEP, STEP, 14)] {
            let s = span(0, pose, before_b, Some(motion(6.0)));
            let got = refreshes(s, 0, pose);
            assert_eq!(got.len(), refreshes_in);
            for (t, want) in &got {
                assert_eq!(*want, held_instant(*t, pose), "t = {t}");
            }
            // in order, each instant shown, the first from a quarter of the pose
            let instants: Vec<u32> = got.iter().filter_map(|(_, w)| w.instant()).collect();
            assert!(instants.is_sorted(), "{instants:?}");
            for k in [2, 4, 6] {
                assert!(instants.contains(&k), "{k}: {instants:?}");
            }
            let quarter = (pose + 3) / 4;
            assert_eq!(want_2x(s, false, quarter, false), Want2x::Invented(2));
            assert_eq!(
                want_2x(s, false, quarter - 1, false),
                Want2x::Stored(Kind::Source)
            );
            assert_eq!(want_2x(s, false, pose - 1, false), Want2x::Invented(6));
            assert_eq!(want_2x(s, false, pose, false), Want2x::Stored(Kind::Source));
            // only the middle instant: the last half of the pose, as before
            for (t, want) in &got {
                assert_eq!(
                    want.middle_only() == Want2x::Invented(4),
                    2 * (pose - t) <= pose,
                    "t = {t}"
                );
            }
        }
        let middle = |pose: i64| {
            let s = span(0, pose, pose - STEP, Some(motion(6.0)));
            refreshes(s, 0, pose)
                .iter()
                .filter(|(_, w)| w.middle_only() == Want2x::Invented(4))
                .count()
        };
        assert_eq!((middle(3 * STEP), middle(2 * STEP)), (10, 7));
        // a pose 1 ms longer (1001/1000 timestamps) is still on threes
        let s = span(0, 3 * STEP + 1_000_000, 2 * STEP, Some(motion(6.0)));
        assert_eq!(want_2x(s, false, 2 * STEP, false), Want2x::Invented(4));
        assert_eq!(want_2x(s, false, STEP, false), Want2x::Invented(2));
        // held for four frames or longer (a pause, not a cadence): the last half frame, as before
        for b in [4 * STEP, 1_000_000_000] {
            let s = span(0, b, b - STEP, Some(motion(6.0)));
            assert_eq!(want_2x(s, false, b - STEP / 2, false), Want2x::Invented(4));
            assert_eq!(
                want_2x(s, false, b - STEP / 2 - 1, false),
                Want2x::Stored(Kind::Source)
            );
        }
        // the stored picture and the other wants pass through
        for w in [Want2x::Stored(Kind::HoldCut), Want2x::Stored(Kind::Source)] {
            assert_eq!(w.middle_only(), w);
            assert_eq!(w.instant(), None);
        }
        assert_eq!(Want2x::Invented(6).middle_only(), Want2x::Invented(4));
        assert_eq!(
            Want2x::Invented(2).middle_only(),
            Want2x::Stored(Kind::Source)
        );
    }

    #[test]
    fn a_difference_above_the_scene_limit_gets_no_invented_picture() {
        let at = STEP - 1;
        let above = span(0, STEP, 0, Some(motion(32.75)));
        assert_eq!(motion(32.75).verdict(), PairVerdict::Motion);
        assert_eq!(
            want_2x(above, false, at, false),
            Want2x::Stored(Kind::HoldCut)
        );
        let at_limit = span(0, STEP, 0, Some(motion(SCENE_CHANGE_DIFF)));
        assert_eq!(want_2x(at_limit, false, at, false), Want2x::Invented(4));
    }

    #[test]
    fn a_late_pair_shows_the_stored_picture_and_never_waits() {
        let s = span(0, STEP, 0, Some(motion(6.0)));
        let want = want_2x(s, false, STEP - 1, false);
        assert_eq!(want, Want2x::Invented(4));
        assert_eq!(want.settle(false), (Pick2x::Stored, Kind::LatePair));
        // the stored half is the same whatever the network says
        let early = want_2x(s, false, 0, false);
        assert_eq!(early.settle(false), (Pick2x::Stored, Kind::Source));
        assert_eq!(early.settle(true), (Pick2x::Stored, Kind::Source));
    }

    #[test]
    fn a_paused_instant_shows_the_players_own_picture() {
        let s = span(0, STEP, 0, Some(motion(6.0)));
        for t in [0, STEP / 2, STEP - 1] {
            assert_eq!(
                want_2x(s, false, t, true).settle(true),
                (Pick2x::Stored, Kind::HoldOff)
            );
        }
        // no next picture yet: as `decide`
        assert_eq!(want_2x(None, true, 0, false), Want2x::Stored(Kind::HoldDup));
        assert_eq!(
            want_2x(None, false, 0, false),
            Want2x::Stored(Kind::LatePair)
        );
    }

    #[test]
    fn the_timeline_after_repeat_removal_at_29_97_gets_one_invented_half_per_kept_picture() {
        // 29.97 fps stored, one repeat in five: the four kept pictures of each group are spread
        // over the group's five stored steps, 41.7 ms apart
        let stored = 1_001_000_000i64 / 30;
        let kept: Vec<i64> = (0..40)
            .map(|i| (i / 4) * 5 * stored + (i % 4) * 5 * stored / 4)
            .collect();
        let mut invented = 0;
        for w in kept.windows(2) {
            let (a, b) = (w[0], w[1]);
            let d = b - a;
            assert!((d - STEP).abs() < 1_000, "{d}");
            let s = span(a, b, a, Some(motion(6.0)));
            for (t, want) in refreshes(s, a, b) {
                assert_eq!(want == Want2x::Invented(4), 2 * (b - t) <= d, "t = {t}");
                invented += usize::from(want == Want2x::Invented(4));
            }
        }
        // 39 pairs, 3 or 4 refreshes in each last half (20.85 ms at 6.06 ms)
        assert!((39 * 3..=39 * 4).contains(&invented), "{invented}");
        // a drawing held over two kept pictures: its instants over its pose
        let s = span(kept[0], kept[2], kept[1], Some(motion(6.0)));
        for (t, want) in refreshes(s, kept[0], kept[2]) {
            assert_eq!(want, held_instant(t - kept[0], kept[2] - kept[0]));
        }
    }

    #[test]
    fn rife2x_shows_the_invented_picture_only_when_wanted_adopted_and_the_rules_pair() {
        let (late, ready) = (
            Want2x::Invented(4).settle(false).1,
            Want2x::Invented(4).settle(true).1,
        );
        assert!(late != ready);
        assert!(shown_2x(Want2x::Stored(Kind::HoldCut), true, true) == (false, Kind::HoldCut));
        assert!(shown_2x(Want2x::Invented(4), true, true) == (true, ready));
        assert!(shown_2x(Want2x::Invented(4), false, true) == (false, late));
        assert!(shown_2x(Want2x::Invented(4), true, false) == (false, late));
    }

    #[test]
    fn a_processor_frame_is_uploaded_once_whoever_asks_first() {
        let uploads = std::cell::Cell::new(0u32);
        let upload = |tag: u32| {
            uploads.set(uploads.get() + 1);
            Ok::<_, ()>(tag)
        };
        let mut copies = VecDeque::new();
        // The analysis uploads frame 7; the run on it reads that copy.
        assert_eq!(copy_of(&mut copies, 7, || upload(70)), Ok(70));
        assert_eq!(copy_of(&mut copies, 7, || upload(71)), Ok(70));
        // The run asks first for frame 8; the analysis then reads the run's copy.
        assert_eq!(copy_of(&mut copies, 8, || upload(80)), Ok(80));
        assert_eq!(copy_of(&mut copies, 8, || upload(81)), Ok(80));
        assert_eq!(uploads.get(), 2);
        // A failed upload keeps nothing: the run does not start, a later ask uploads again.
        assert_eq!(copy_of(&mut copies, 9, || Err::<u32, ()>(())), Err(()));
        assert_eq!(copy_of(&mut copies, 9, || upload(90)), Ok(90));
        // At most `COPIES` kept, the oldest dropped first.
        for id in 10..20 {
            copy_of(&mut copies, id, || upload(id as u32 * 10)).unwrap();
        }
        assert_eq!(copies.len(), COPIES);
        assert_eq!(copies.front().map(|c| c.0), Some(12));
    }

    #[test]
    fn at_a_frame_boundary_the_file_frame_on_screen_never_shows_another_pairs_picture() {
        use crate::neural_slices::PairKind::{Duplicate as D, Motion as M};
        let (b, next_of_b) = (Some(2), Some(3));
        // The frame before `b` on screen: the rule's pair is the scheduler's.
        assert!(rule_pair_2x(
            1,
            [b, next_of_b, None],
            [Some(M), Some(M), None],
            b
        ));
        assert_eq!(pair_2x(Want2x::Invented(4), true), Want2x::Invented(4));
        // Repeats of the drawing on screen come first, then `b`: still the rule's pair.
        assert!(rule_pair_2x(
            0,
            [Some(1), b, None],
            [Some(D), Some(M), None],
            b
        ));
        assert!(rule_pair_2x(
            9,
            [Some(0), Some(1), b],
            [Some(D), Some(D), Some(M)],
            b
        ));
        assert!(!rule_pair_2x(
            0,
            [Some(1), b, None],
            [Some(M), Some(M), None],
            b
        ));
        // A frame ahead whose classification has not arrived: no ask.
        assert!(!rule_pair_2x(
            0,
            [Some(1), b, None],
            [None, Some(M), None],
            b
        ));
        // `b` itself on screen while the instant is still before it: no ask, the file frame.
        assert!(!rule_pair_2x(
            2,
            [next_of_b, Some(4), None],
            [Some(D), Some(M), None],
            b
        ));
        let early = pair_2x(Want2x::Invented(2), false);
        assert_eq!(early, Want2x::Stored(Kind::Source));
        assert_eq!(shown_2x(early, true, false), (false, Kind::Source));
        assert!(!rule_pair_2x(0, [None; 3], [None; 3], None));
        let stored = Want2x::Stored(Kind::HoldCut);
        assert_eq!(pair_2x(stored, false), stored);
    }

    #[test]
    fn ahead_target_waits_for_camera_blend_then_falls_back_before_deadline() {
        let interval = 6_060_606; // 165 Hz
        // pics: (ns, raw_id, shown_id, tried)
        let pics = vec![
            (0, 10, Some(110), true),
            (STEP, 11, Some(111), true),
            (2 * STEP, 12, None, false), // C not tried yet
        ];
        // 1) While B (11 / 111) is not saved yet, target B first.
        assert_eq!(
            pick_ahead_target(
                &pics,
                None,
                (0, false),
                true,
                1_000_000,
                interval,
                2,
                [Some(110), None],
                None
            ),
            Some(AheadPick::Pic {
                index: 1,
                use_shown: true,
            })
        );
        // 2) Once A and B are saved, before deadline (3 * 6.06ms = 18.2ms): wait for C's blend.
        assert_eq!(
            pick_ahead_target(
                &pics,
                None,
                (0, false),
                true,
                10_000_000,
                interval,
                2,
                [Some(110), Some(111)],
                None
            ),
            None
        );
        // 3) At/within deadline without C blended: fall back to C's raw frame so slices finish in time.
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
        // 4) Once C is blended and raw wasn't started yet, pick C's blended frame.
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
        // 5) If raw (12) already started slicing before deadline, keep tracking raw (12).
        assert_eq!(
            pick_ahead_target(
                &blended,
                None,
                (0, false),
                true,
                STEP - 10_000_000,
                interval,
                2,
                [Some(110), Some(111)],
                Some(12)
            ),
            Some(AheadPick::Pic {
                index: 2,
                use_shown: false,
            })
        );
        // 6) If pics only has [A, B] at deadline, pick first upcoming frame past B.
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

    /// After a picture drawn as decoded the chain goes on from that picture, under the file's own
    /// name unless its camera copy already has a run.
    #[test]
    fn the_chain_goes_on_from_a_picture_drawn_as_decoded() {
        let none = [None; 2];
        let raws = [10, 11, 12];
        // An in-between: always from the pair on screen.
        assert_eq!(
            chain_from(&raws, Some(11), false, true, true, none),
            Some(0)
        );
        // Decoded, before and at the frame boundary.
        assert_eq!(
            chain_from(&raws, Some(11), true, true, false, none),
            Some(0)
        );
        assert_eq!(
            chain_from(&raws, Some(12), true, true, false, none),
            Some(1)
        );
        // Nothing decoded after it, a repeat of the drawing, or not in Camera: the file's next.
        assert_eq!(chain_from(&raws, None, true, true, false, none), None);
        assert_eq!(chain_from(&raws, Some(19), true, true, false, none), None);
        assert_eq!(chain_from(&raws, Some(11), true, false, false, none), None);
        // Already saved: what follows it.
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
        // B stored: C at once, under its own name.
        assert_eq!(pick([Some(10), Some(11)], None), of(2, false));
        assert_eq!(pick([Some(11), Some(12)], None), None);
    }

    #[test]
    fn lookahead_gap_never_throttles_60hz_or_filling_window() {
        // 60 Hz (16.67 ms): always 1 refresh gap even when lookahead is full.
        assert_eq!(lookahead_gap(1, 16_666_667), 1);
        assert_eq!(lookahead_gap(4, 16_666_667), 1);
        // 165 Hz (6.06 ms): 1 while filling (< 4 pics), ~12 ms (2 refreshes) once full.
        assert_eq!(lookahead_gap(2, 6_060_606), 1);
        assert_eq!(lookahead_gap(4, 6_060_606), 2);
        // 240 Hz (4.17 ms): 3 refreshes (~12.5 ms) once full.
        assert_eq!(lookahead_gap(4, 4_166_667), 3);
    }
}
