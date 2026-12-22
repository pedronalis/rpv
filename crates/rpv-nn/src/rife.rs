//! The RIFE 4.26 runner (`lab/nn/FORMAT.md`, "RIFE bundle"): the six files of the bundle as plans, the passes
//! between them (`rife_wgsl.rs`) and the pictures it keeps, as one ordered list of steps.
//!
//! The caller pushes one restored picture at a time (its buffer, bound once at creation, holds it when the
//! first step runs); the runner keeps the RGB and the head features of the previous picture, so the colour pass
//! and the head run once per picture and the pair (previous, new) runs the five blocks and the final pass.
use crate::{
    Error, Model, NN_BUDGET, Plan, Precision, Result,
    exec::{
        PipelineBank, ScratchPool, UploadBatch, allocate_for, barrier, barrier_compute,
        create_buffer, measure, one_shot,
    },
    frame::FRAME_IN_SETS,
    inv,
    rife_wgsl::{self, SCALES},
    sha256,
};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use serde_json::Value;
use std::{ops::Range, path::Path, sync::Arc};

/// The compiled passes in pipeline order (`rife_wgsl::passes`):
/// 0..17 legacy (`colour`, `input0..4`, `final`, `fit`, `hold`, `close`, `colour_yuv`, `final_420`,
/// `input1..4_p32`, `colour_yuv_head0`), 17..36 Wave 1 TMU/general/canvas/yuv passes.
static PASSES: [&[u8]; 36] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input0.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input1.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input2.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input3.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input4.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-fit.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-hold.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-close.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour_yuv.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final_420.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input1_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input2_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input3_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input4_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour_yuv_head0.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour_yuv_tmu.spv.z")),
    include_bytes!(concat!(
        env!("OUT_DIR"),
        "/nn-rife-colour_yuv_head0_tmu.spv.z"
    )),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour_general.spv.z")),
    include_bytes!(concat!(
        env!("OUT_DIR"),
        "/nn-rife-colour_general_tmu.spv.z"
    )),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-feat_to_tex.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input0_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input1_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input2_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input3_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input4_tmu.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input1_tmu_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input2_tmu_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input3_tmu_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input4_tmu_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-extract_s8_flow.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final_canvas_fp32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final_canvas_fp16.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final_yuv.spv.z")),
];
const PASS_COLOUR_TMU: usize = 17;
const PASS_COLOUR_YUV_TMU: usize = 18;
const PASS_COLOUR_YUV_HEAD0_TMU: usize = 19;
const PASS_COLOUR_GENERAL: usize = 20;
const PASS_COLOUR_GENERAL_TMU: usize = 21;
const PASS_FEAT_TO_TEX: usize = 22;
const PASS_INPUT0_TMU: usize = 23;
const PASS_INPUT1_TMU_P32: usize = 28;
const PASS_EXTRACT_S8_FLOW: usize = 32;
const PASS_FINAL_CANVAS_FP32: usize = 33;
const PASS_FINAL_CANVAS_FP16: usize = 34;
const PASS_FINAL_YUV: usize = 35;

const BINDINGS: u32 = 12;
/// Picture width and height, padded width and height, `zero`, `hold` flags, `matrix`, `full`, `ten` and `uv` for
/// `final_420`, blocks' timestep `t` (f32), and pan-aware `sigma_bg` (f32, 0 = legacy, < 0 = auto median).
const PUSH_BYTES: usize = 48;
/// `colour_yuv` push constants: 8 shared `HEADER` words + `cx`, `cy`, `scale`, `unit`.
const PUSH_BYTES_YUV: usize = 48;
/// `colour_yuv_head0` push constants: `PUSH_BYTES_YUV` + `w_off`, `b_off`, `out_scale`, `slope`.
const PUSH_BYTES_YUV_HEAD0: usize = 64;
/// `colour_general` push constants: 8 shared `HEADER` words + `cx`, `cy`, `scale`, `unit`, `layout_flags`, `src_w`, `src_h`, `pad0`.
const PUSH_BYTES_GENERAL: usize = 64;
/// `final_canvas` push constants: 21 words.
const PUSH_BYTES_CANVAS: usize = 84;
/// `final_yuv` push constants: 20 words.
const PUSH_BYTES_FINAL_YUV: usize = 80;

/// Input plane layout accepted by [`Rife::set_frame_in_ext`] and [`Rife::record_final_yuv`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum ChromaLayout {
    #[default]
    SemiPlanar420 = 0,
    Planar420 = 1,
    Planar422 = 2,
    Planar440 = 3,
    Planar444 = 4,
    SemiPlanar422 = 5,
    SemiPlanar444 = 6,
    Gbr = 7,
}

/// Transfer function used by `colour_general` to tone-map HDR frames into RIFE's SDR-trained input space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum Transfer {
    #[default]
    Sdr = 0,
    Pq = 1,
    Hlg = 2,
}

/// Extended decoded input frame descriptor for [`Rife::set_frame_in_ext`].
#[derive(Clone, Copy, Debug)]
pub struct RifeFrameIn {
    pub planes: [vk::ImageView; 3],
    pub plane_count: u8,
    pub extent: [u32; 2],
    pub layout: vk::ImageLayout,
    pub chroma: ChromaLayout,
    pub bit_depth: u8,
    pub high_aligned: bool,
    pub crop: [u32; 2],
    pub transfer: Transfer,
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

/// Per-pair camera pan and grain parameters applied by `hold`, `final_canvas`, and `final_yuv`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RifePanParams {
    /// Affine displacement field `(a00, a01, tx, a10, a11, ty)` in internal pixel coordinates.
    pub h_cam: [f32; 6],
    /// Noise floor in 8-bit levels (`0.0` = legacy exact, `< 0.0` = auto median histogram, `> 0.0` = explicit).
    pub sigma_bg: f32,
    /// Enable Wave-0 winning `var_b` C1 continuous variance-preserving grain residual (`false` = `var_a`).
    pub var_b_grain: bool,
}

impl Default for RifePanParams {
    fn default() -> Self {
        Self {
            h_cam: [0.0; 6],
            sigma_bg: 0.0,
            var_b_grain: true,
        }
    }
}

/// Target descriptors for post-restoration linear `SavedCanvas` synthesis ([`Rife::record_final_canvas`]).
#[derive(Clone, Copy, Debug)]
pub struct RifeCanvasTarget {
    pub canvas0: vk::ImageView,
    pub canvas1: vk::ImageView,
    pub target: vk::ImageView,
    pub layout0: vk::ImageLayout,
    pub layout1: vk::ImageLayout,
    pub target_layout: vk::ImageLayout,
    pub fp16: bool,
    pub canvas: [u32; 2],
    pub origin: [u32; 2],
    pub output: [u32; 2],
    pub black_nits: f32,
    pub peak_nits: f32,
    pub has_b: bool,
}

/// Source and layout descriptors for zero-RGB-roundtrip YUV synthesis ([`Rife::record_final_yuv`]).
#[derive(Clone, Copy, Debug)]
pub struct RifeYuvTarget {
    pub planes0: [vk::ImageView; 3],
    pub planes1: [vk::ImageView; 3],
    pub plane_count: u8,
    pub extent: [u32; 2],
    pub layout0: vk::ImageLayout,
    pub layout1: vk::ImageLayout,
    pub chroma: ChromaLayout,
    pub src_bit_depth: u8,
    pub src_high_aligned: bool,
    pub dst_ten: bool,
    pub crop: [u32; 2],
    pub has_b: bool,
}

/// Build-time/runner options for [`Rife`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RifeOptions {
    pub hold: bool,
    /// Keep all 208 output channels on `block4` (needed only when inspecting `block4_k2` feature channels).
    pub keep_block4_feat: bool,
    /// Replace `FrameIn` + `colour` with fused `colour_yuv` reading decoded Y/UV textures directly.
    pub fused_frame_in: bool,
    /// Replace `final` + `FrameOut` with fused `final_420` when `width % 4 == 0` (falls back to unfused otherwise).
    pub fused_frame_out: bool,
    /// Use `RGBA16F` textures + hardware bilinear TMU sampling for `pic0/1` and `feat0/1` in `input0..4`.
    pub tmu_input: bool,
    /// Internal pyramid scale divisor: `0` = auto (`2` above 1080p, `1` otherwise), or explicit `1` / `2`.
    pub internal_scale: u32,
    /// Skip allocating the legacy `OUT` buffer (for `record_final_canvas`-only runners).
    pub canvas_only: bool,
}

impl Default for RifeOptions {
    fn default() -> Self {
        Self {
            hold: rife_hold(),
            keep_block4_feat: false,
            fused_frame_in: false,
            fused_frame_out: false,
            tmu_input: false,
            internal_scale: 0,
            canvas_only: false,
        }
    }
}

/// Y'CbCr color matrix used by RIFE's colour and final passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum ColorMatrix {
    #[default]
    Bt709 = 0,
    Bt601 = 1,
    Bt2020 = 2,
    Smpte240m = 3,
    Fcc = 4,
}
impl ColorMatrix {
    pub fn from_h273(code: u16) -> Self {
        match code {
            4 => Self::Fcc,
            5 | 6 => Self::Bt601,
            7 => Self::Smpte240m,
            9 | 10 => Self::Bt2020,
            _ => Self::Bt709,
        }
    }
}
/// Whether the final pass shows picture k where the two warps disagree (the hold pass, fix B). Off leaves the
/// letter lock of the fit pass as it is. On by the owner's vote (6 screens won, 4 tied, none lost), large held
/// areas included.
pub(crate) const RIFE_HOLD: bool = true;

/// [`RIFE_HOLD`], or `RPV_RIFE_HOLD` (`0` off, `1` on) read once per process, for A/B runs of one build.
pub fn rife_hold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_hold(std::env::var("RPV_RIFE_HOLD").ok().as_deref()))
}
pub(crate) fn parse_hold(v: Option<&str>) -> bool {
    match v.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => RIFE_HOLD,
    }
}
/// Indices into `Rife::buffers`: RGB of the two slots, head features of the two slots, the output, the five
/// blocks' pass parameters.
const RGB: usize = 0;
const FEAT: usize = 2;
const OUT: usize = 4;
const PRM: usize = 5;
const FIT: usize = 10;
const HOLD: usize = 11;
const COARSE: usize = 12;

fn code_scale_unit(bit_depth: u8, high_aligned: bool) -> Result<(f32, f32)> {
    match (bit_depth, high_aligned) {
        (8, _) => Ok((255.0, 255.0)),
        (10, true) => Ok((65535.0, 65280.0)),
        (10, false) => Ok((65535.0, 1020.0)),
        (12, true) => Ok((65535.0, 65280.0)),
        (12, false) => Ok((65535.0, 4080.0)),
        _ => Err(inv(format!("unsupported RIFE input bit depth {bit_depth}"))),
    }
}

pub(crate) fn resolve_internal_scale(size: [u32; 2], requested: u32) -> Result<u32> {
    match requested {
        0 => Ok(if size[0] > 1920 || size[1] > 1080 {
            2
        } else {
            1
        }),
        1 | 2 => Ok(requested),
        other => Err(inv(format!("invalid RIFE internal_scale {other}"))),
    }
}

/// One file of the bundle and, for a block, the parameters of its input pass: per quad four gains, then the
/// quad's scale four times.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Part {
    pub(crate) file: String,
    pub(crate) sha256: [u8; 32],
    pub(crate) params: Vec<f32>,
}

fn hex32(s: &str) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    if s.len() != 64 || !s.is_ascii() {
        return Err(inv("manifest: sha256"));
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| inv("manifest: sha256"))?;
    }
    Ok(out)
}

fn part(v: &Value) -> Result<Part> {
    let file = v["file"].as_str().ok_or_else(|| inv("manifest: file"))?;
    // The files sit beside the manifest: a name is never a path.
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return Err(inv("manifest: file name"));
    }
    Ok(Part {
        file: file.into(),
        sha256: hex32(v["sha256"].as_str().unwrap_or(""))?,
        params: Vec::new(),
    })
}

/// The largest manifest or part file read.
const MAX_FILE: u64 = 64 << 20;

/// The network channel the compiled input passes write as input channel `c` of block `i` (the j-th channel of a
/// kind takes that kind's j-th value): img0, timestep (14), img1, 15 (none in block 0), the features or warped
/// features, then block 1-4's eight features and flow quad in order.
pub(crate) fn src(i: usize, c: usize) -> Value {
    match c {
        0..=2 => c.into(),
        3 => 14.into(),
        4..=6 => (c - 1).into(),
        7 if i == 0 => Value::Null,
        7 => 15.into(),
        8..=15 => (c - 2).into(),
        _ => c.into(),
    }
}

/// The six parts of the manifest (head, blocks 0..=4), refused unless its SHA-256 is `expected` and everything
/// the compiled passes bake in (each channel's kind and source channel, gains, scales, timestep code, the block
/// output order) matches it.
pub(crate) fn parse_manifest(bytes: &[u8], expected: &[u8; 32]) -> Result<[Part; 6]> {
    if sha256(bytes) != *expected {
        return Err(Error::Sha256Mismatch);
    }
    let m: Value = serde_json::from_slice(bytes).map_err(|e| inv(format!("manifest: {e}")))?;
    if m["pad_multiple"] != 64 {
        return Err(inv("manifest: pad_multiple is not 64"));
    }
    let blocks = m["blocks"]
        .as_array()
        .filter(|b| b.len() == 5)
        .ok_or_else(|| inv("manifest: five blocks"))?;
    let mut parts = vec![part(&m["head"])?];
    for (i, b) in blocks.iter().enumerate() {
        let kinds = rife_wgsl::kinds(i);
        let differs = || {
            inv(format!(
                "manifest: block {i} differs from the compiled passes"
            ))
        };
        let is = |key: &str, v: usize| b[key].as_u64() == Some(v as u64);
        if !(is("index", i)
            && is("s", SCALES[i] as usize)
            && is("cin", kinds.len())
            && is("output_channels", 208)
            && is("timestep_code", 64))
        {
            return Err(differs());
        }
        let channels = b["channels"]
            .as_array()
            .filter(|c| c.len() == kinds.len())
            .ok_or_else(differs)?;
        let quads = b["quads"]
            .as_array()
            .filter(|q| q.len() == kinds.len() / 4)
            .ok_or_else(differs)?;
        let mut p = part(b)?;
        for (q, quad) in quads.iter().enumerate() {
            let scale = quad["scale"]
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(differs)? as f32;
            if quad["kinds"] != Value::from(kinds[4 * q..4 * q + 4].to_vec()) {
                return Err(differs());
            }
            for (c, ch) in channels[4 * q..4 * q + 4].iter().enumerate() {
                let gain = ch["gain"].as_f64().filter(|g| g.is_finite() && *g > 0.0);
                if ch["n"] != 4 * q + c
                    || ch["kind"] != kinds[4 * q + c]
                    || ch["src"] != src(i, 4 * q + c)
                    || gain.is_none()
                {
                    return Err(differs());
                }
                p.params.push(gain.unwrap() as f32);
            }
            if let Some(t) = kinds[4 * q..4 * q + 4]
                .iter()
                .position(|k| *k == "timestep")
                && ((0.5 * p.params[8 * q + t]) / scale).round_ties_even() != 64.0
            {
                return Err(inv(format!("manifest: block {i} timestep code is not 64")));
            }
            p.params.extend([scale; 4]);
        }
        parts.push(p);
    }
    // The final and input passes read block outputs at channel 52 P + (4 sub + ch | 16 + sub | 20 + 8 sub + ch - 5).
    let order = m["block_output_order"]
        .as_array()
        .filter(|o| o.len() == 208)
        .ok_or_else(|| inv("manifest: block_output_order"))?;
    for (n, e) in order.iter().enumerate() {
        let get = |k: &str| e[k].as_u64().unwrap_or(99) as usize;
        let (p, s, c) = (get("phase"), get("sub"), get("ch"));
        let at = if c < 4 {
            4 * s + c
        } else if c == 4 {
            16 + s
        } else {
            20 + 8 * s + c - 5
        };
        if p >= 4 || s >= 4 || c >= 13 || 52 * p + at != n {
            return Err(inv(
                "manifest: block_output_order differs from the compiled passes",
            ));
        }
    }
    Ok(parts.try_into().unwrap())
}

/// Pictures pushed; head runs and pairs whose steps were recorded (the features copy, the final pass), once per push.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub pushed: u64,
    pub heads: u64,
    pub pairs: u64,
}

/// What the newest slot holds of the last push's picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stored {
    /// Its features copy is not recorded, or was abandoned.
    #[default]
    Nothing,
    /// Its features copy is recorded in a command buffer not yet confirmed as submitted.
    Recorded,
    /// The command buffer that carries its features copy was submitted: the next push may pair with it.
    Confirmed,
}

/// Which slot holds the newest picture and what it holds, whether the last push handed out a pair, the step
/// its next range starts at, and the generation of the last push (a range handed out earlier is refused).
/// Every rule [`Rife::record`] applies is decided here, without a device.
#[derive(Default)]
pub(crate) struct Cache {
    pub(crate) newest: usize,
    pub(crate) stored: Stored,
    /// The last push handed out the pair (previous, new): its steps past the push's own may be recorded.
    pair: bool,
    /// The step the next range of the last push starts at; none after an abandon or a reset (and before the
    /// first push).
    next: Option<usize>,
    /// The last push handed out a pair whose final pass is not recorded yet.
    pair_pending: bool,
    pub(crate) generation: u64,
    pub(crate) counters: Counters,
}

impl Cache {
    /// A new picture takes the other slot; true when the pair (previous, new) is handed out. The previous
    /// picture pairs only once the command buffer carrying its features copy is confirmed as submitted: a push
    /// after an abandoned, unconfirmed or never recorded features copy pairs nothing.
    pub(crate) fn push(&mut self, cut: bool) -> bool {
        self.newest ^= 1;
        self.generation += 1;
        self.counters.pushed += 1;
        let pair = self.stored == Stored::Confirmed && !cut;
        self.stored = Stored::Nothing;
        (self.pair, self.next, self.pair_pending) = (pair, Some(0), pair);
        pair
    }

    /// Whether `steps` (of `len`, the first `push` the pushed picture's own) of push `generation` may be
    /// recorded now: in bounds, of the last push, not abandoned or reset, the pair's steps only with a pair,
    /// and starting where the previous range ended (no step skipped or repeated). `replay`: steps already run
    /// again, for tools, wholly before that point instead.
    pub(crate) fn admit(
        &self,
        generation: u64,
        steps: &Range<usize>,
        len: usize,
        push: usize,
        replay: bool,
    ) -> Result<()> {
        if steps.start > steps.end || steps.end > len {
            return Err(inv("step range out of bounds"));
        }
        if generation != self.generation {
            return Err(inv("the steps of an older push"));
        }
        let Some(next) = self.next else {
            return Err(inv("the steps of an abandoned or reset push"));
        };
        if !self.pair && steps.end > push {
            return Err(inv(
                "the pair's steps without a pair (first picture, reset or cut)",
            ));
        }
        if replay {
            if steps.end > next {
                return Err(inv("a replay of steps not yet run"));
            }
        } else if steps.start != next {
            return Err(inv("a step range that skips or repeats steps"));
        }
        Ok(())
    }

    /// `step` of the last push was recorded; `head_last` is the index of the last `Head` step, `last` is the final pass.
    pub(crate) fn recorded(&mut self, step: Step, head_last: usize, last: bool) {
        if step == Step::Head(head_last) && self.stored == Stored::Nothing {
            self.stored = Stored::Recorded;
            self.counters.heads += 1;
        }
        if last && self.pair_pending {
            self.pair_pending = false;
            self.counters.pairs += 1;
        }
    }

    /// A range admitted (not a replay) was recorded: the next one starts at `end`.
    pub(crate) fn advance(&mut self, end: usize) {
        self.next = Some(end);
    }

    /// Every range of push `generation` recorded so far was submitted: its features copy, if recorded, is
    /// stored. A confirmation for an older push changes nothing.
    pub(crate) fn confirm(&mut self, generation: u64) {
        if generation == self.generation && self.stored == Stored::Recorded {
            self.stored = Stored::Confirmed;
        }
    }

    /// A recorded range of the last push will never run (a failed submit, a dropped command buffer): an
    /// unconfirmed features copy is forgotten and no later range of that push is admitted. A confirmed
    /// picture stays (its copy ran; the abandoned steps never write its slot).
    pub(crate) fn abandon(&mut self) {
        if self.stored == Stored::Recorded {
            self.stored = Stored::Nothing;
        }
        (self.next, self.pair_pending) = (None, false);
    }

    pub(crate) fn reset(&mut self) {
        self.stored = Stored::Nothing;
        (self.pair, self.next, self.pair_pending) = (false, None, false);
        self.generation += 1;
    }

    /// The last push handed out a pair.
    pub(crate) fn pair_handed_out(&self) -> bool {
        self.pair
    }

    /// A range of the last push may still be recorded (not abandoned or reset).
    pub(crate) fn admitted(&self) -> bool {
        self.next.is_some()
    }

    /// The last push's next range starts at `step`.
    pub(crate) fn starts_at(&self, step: usize) -> bool {
        self.next == Some(step)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A pass: 0 colour / colour_yuv, 1 + i block i's input, 6 final / final_420, 7 fit, 8 hold, 9 close.
    Pass(usize),
    Head(usize),
    Block(usize, usize),
}

/// The steps for a head of `head` steps and blocks of `blocks` steps, and how many of them a pushed picture alone
/// runs (colour, head); the rest is the pair.
#[cfg(test)]
pub(crate) fn step_list(head: usize, blocks: [usize; 5], hold: bool) -> (Vec<Step>, usize) {
    step_list_full(0, head, blocks, hold, true)
}

pub(crate) fn step_list_full(
    head_start: usize,
    head: usize,
    blocks: [usize; 5],
    hold: bool,
    include_final: bool,
) -> (Vec<Step>, usize) {
    let mut v = vec![Step::Pass(0)];
    v.extend((head_start..head).map(Step::Head));
    let push = v.len();
    for (i, &n) in blocks.iter().enumerate() {
        v.push(Step::Pass(1 + i));
        v.extend((0..n).map(|k| Step::Block(i, k)));
    }
    v.push(Step::Pass(7));
    if hold {
        v.push(Step::Pass(8));
        v.push(Step::Pass(9));
    }
    if include_final {
        v.push(Step::Pass(6));
    }
    (v, push)
}

pub(crate) fn split_instant_flow_steps(
    steps: &[Step],
    push_steps: usize,
) -> (Range<usize>, Range<usize>) {
    let end = steps
        .iter()
        .position(|s| matches!(s, Step::Pass(7)))
        .unwrap_or(steps.len());
    let split = steps[push_steps..end]
        .iter()
        .position(|s| matches!(s, Step::Pass(5)))
        .map(|rel| push_steps + rel)
        .unwrap_or(end);
    (push_steps..split, split..end)
}

struct VkImg {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl VkImg {
    fn null() -> Self {
        Self {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        }
    }
    fn create(
        owner: &dyn DeviceOwner,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        used: &mut u64,
    ) -> Result<Self> {
        let d = owner.device();
        unsafe {
            let image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .usage(usage),
                None,
            )?;
            let req = d.get_image_memory_requirements(image);
            let local = [
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::empty(),
            ];
            let Some(ty) = crate::exec::memory_type(&owner.memory(), req.memory_type_bits, &local)
            else {
                d.destroy_image(image, None);
                return Err(inv("no memory type for RIFE RGBA16F image"));
            };
            let memory = match d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            ) {
                Ok(m) => m,
                Err(e) => {
                    d.destroy_image(image, None);
                    return Err(e.into());
                }
            };
            if let Err(e) = d.bind_image_memory(image, memory, 0) {
                d.destroy_image(image, None);
                d.free_memory(memory, None);
                return Err(e.into());
            }
            let view = match d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        level_count: 1,
                        layer_count: 1,
                        ..Default::default()
                    }),
                None,
            ) {
                Ok(v) => v,
                Err(e) => {
                    d.destroy_image(image, None);
                    d.free_memory(memory, None);
                    return Err(e.into());
                }
            };
            *used = used.saturating_add(req.size);
            Ok(Self {
                image,
                memory,
                view,
            })
        }
    }
    fn destroy(&mut self, d: &ash::Device) {
        unsafe {
            if self.view != vk::ImageView::null() {
                d.destroy_image_view(self.view, None);
                self.view = vk::ImageView::null();
            }
            if self.image != vk::Image::null() {
                d.destroy_image(self.image, None);
                self.image = vk::Image::null();
            }
            if self.memory != vk::DeviceMemory::null() {
                d.free_memory(self.memory, None);
                self.memory = vk::DeviceMemory::null();
            }
        }
    }
}

fn img_barrier(
    d: &ash::Device,
    cb: vk::CommandBuffer,
    image: vk::Image,
    old_layout: vk::ImageLayout,
    new_layout: vk::ImageLayout,
    src_access: vk::AccessFlags,
    dst_access: vk::AccessFlags,
) {
    let sub = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        level_count: 1,
        layer_count: 1,
        ..Default::default()
    };
    let b = [vk::ImageMemoryBarrier::default()
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .image(image)
        .subresource_range(sub)];
    unsafe {
        d.cmd_pipeline_barrier(
            cb,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &b,
        );
    }
}

struct PassSet {
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    sets: Vec<vk::DescriptorSet>,
    next: usize,
}

impl PassSet {
    fn empty() -> Self {
        Self {
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            next: 0,
        }
    }
    fn destroy(&mut self, d: &ash::Device) {
        unsafe {
            if self.pipeline != vk::Pipeline::null() {
                d.destroy_pipeline(self.pipeline, None);
                self.pipeline = vk::Pipeline::null();
            }
            if self.pool != vk::DescriptorPool::null() {
                d.destroy_descriptor_pool(self.pool, None);
                self.pool = vk::DescriptorPool::null();
            }
            if self.layout != vk::PipelineLayout::null() {
                d.destroy_pipeline_layout(self.layout, None);
                self.layout = vk::PipelineLayout::null();
            }
            if self.set_layout != vk::DescriptorSetLayout::null() {
                d.destroy_descriptor_set_layout(self.set_layout, None);
                self.set_layout = vk::DescriptorSetLayout::null();
            }
        }
    }
}

struct TmuResources {
    owner: Arc<dyn DeviceOwner>,
    pic_imgs: [VkImg; 2],
    feat_imgs: [VkImg; 2],
    sampler: vk::Sampler,
    feat_to_tex: PassSet,
    colour_tmu: PassSet,
    input_set_layout: vk::DescriptorSetLayout,
    input_layout: vk::PipelineLayout,
    input_pool: vk::DescriptorPool,
    input_pipelines: [vk::Pipeline; 5],
    input_sets: [[vk::DescriptorSet; 2]; 5],
}

impl Drop for TmuResources {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for img in &mut self.pic_imgs {
                img.destroy(d);
            }
            for img in &mut self.feat_imgs {
                img.destroy(d);
            }
            if self.sampler != vk::Sampler::null() {
                d.destroy_sampler(self.sampler, None);
            }
            self.feat_to_tex.destroy(d);
            self.colour_tmu.destroy(d);
            for &p in &self.input_pipelines {
                if p != vk::Pipeline::null() {
                    d.destroy_pipeline(p, None);
                }
            }
            if self.input_pool != vk::DescriptorPool::null() {
                d.destroy_descriptor_pool(self.input_pool, None);
            }
            if self.input_layout != vk::PipelineLayout::null() {
                d.destroy_pipeline_layout(self.input_layout, None);
            }
            if self.input_set_layout != vk::DescriptorSetLayout::null() {
                d.destroy_descriptor_set_layout(self.input_set_layout, None);
            }
        }
    }
}

struct ExtResources {
    owner: Arc<dyn DeviceOwner>,
    sampler: vk::Sampler,
    colour_general: PassSet,
    pending_general: Option<(RifeFrameIn, [u8; PUSH_BYTES_GENERAL])>,
    extract_s8: PassSet,
    final_canvas_fp32: PassSet,
    final_canvas_fp16: PassSet,
    final_yuv: PassSet,
}

impl Drop for ExtResources {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            self.colour_general.destroy(d);
            self.extract_s8.destroy(d);
            self.final_canvas_fp32.destroy(d);
            self.final_canvas_fp16.destroy(d);
            self.final_yuv.destroy(d);
            if self.sampler != vk::Sampler::null() {
                d.destroy_sampler(self.sampler, None);
            }
        }
    }
}

/// Owned Vulkan resources cleaned up on Drop even if initialization fails before returning `Rife`.
struct YuvInputPass {
    owner: Arc<dyn DeviceOwner>,
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    sets: [[vk::DescriptorSet; FRAME_IN_SETS]; 2],
    next: [usize; 2],
    pending_views: Option<[vk::ImageView; 2]>,
    pending_layout: vk::ImageLayout,
    push: [u8; PUSH_BYTES_YUV_HEAD0],
    push_len: usize,
    groups: [u32; 3],
}

impl Drop for YuvInputPass {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            if self.pipeline != vk::Pipeline::null() {
                d.destroy_pipeline(self.pipeline, None);
            }
            if self.pool != vk::DescriptorPool::null() {
                d.destroy_descriptor_pool(self.pool, None);
            }
            if self.layout != vk::PipelineLayout::null() {
                d.destroy_pipeline_layout(self.layout, None);
            }
            if self.set_layout != vk::DescriptorSetLayout::null() {
                d.destroy_descriptor_set_layout(self.set_layout, None);
            }
        }
    }
}

struct OwnedBufs {
    owner: Arc<dyn DeviceOwner>,
    bufs: Vec<(vk::Buffer, vk::DeviceMemory)>,
}

impl OwnedBufs {
    fn new(owner: Arc<dyn DeviceOwner>) -> Self {
        Self {
            owner,
            bufs: Vec::new(),
        }
    }
}

impl Drop for OwnedBufs {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &(buffer, memory) in &self.bufs {
                d.destroy_buffer(buffer, None);
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
        }
    }
}

/// RIFE 4.26 on a device for one picture size. Owns its plans, buffers, pipelines and descriptor sets; the
/// caller keeps the device alive and idle (no submitted work using the runner) until it is dropped.
pub struct Rife {
    owner: Arc<dyn DeviceOwner>,
    head: Plan,
    blocks: Vec<Plan>,
    buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
    pipelines: Vec<vk::Pipeline>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    /// Per pass (`0..=8`), one set per slot of the newest picture (`[0]` unused when `fused_frame_in`).
    sets: Vec<[vk::DescriptorSet; 2]>,
    yuv_in: Option<YuvInputPass>,
    tmu: Option<TmuResources>,
    ext: Option<ExtResources>,
    head_start: usize,
    fused_frame_out: bool,
    canvas_only: bool,
    internal_scale: u32,
    source_size: [u32; 2],
    ten: bool,
    groups: Vec<[u32; 3]>,
    steps: Vec<Step>,
    push_steps: usize,
    push: [u8; PUSH_BYTES],
    pan: RifePanParams,
    size: [u32; 2],
    feat_bytes: u64,
    allocated: u64,
    cache: Cache,
}

impl Rife {
    /// Loads the manifest (its SHA-256 must be `manifest_sha256`) and the six files beside it (each checked
    /// against the manifest) for pictures of `size` (width, height), padded to multiples of 64. `source` is the
    /// buffer the caller's restored pictures arrive in and its size, exactly width x height x 16 bytes: Y'CbCr
    /// coded / 255, one float quad per pixel, row-major (the restoration plan's output layout); see
    /// [`Rife::set_source`] when that buffer is rebuilt. Each file must be a regular file of at most 64 MiB.
    pub fn new(
        owner: Arc<dyn DeviceOwner>,
        manifest: &Path,
        manifest_sha256: &[u8; 32],
        size: [u32; 2],
        source: (vk::Buffer, u64),
    ) -> Result<Rife> {
        Self::new_with_budget(owner, manifest, manifest_sha256, size, source, NN_BUDGET)
    }

    pub fn new_with_budget(
        owner: Arc<dyn DeviceOwner>,
        manifest: &Path,
        manifest_sha256: &[u8; 32],
        size: [u32; 2],
        source: (vk::Buffer, u64),
        budget: u64,
    ) -> Result<Rife> {
        Self::new_with_hold(
            owner,
            manifest,
            manifest_sha256,
            size,
            source,
            budget,
            rife_hold(),
        )
    }

    /// [`Rife::new_with_budget`] with the hold pass on or off whatever [`rife_hold`] says.
    pub fn new_with_hold(
        owner: Arc<dyn DeviceOwner>,
        manifest: &Path,
        manifest_sha256: &[u8; 32],
        size: [u32; 2],
        source: (vk::Buffer, u64),
        budget: u64,
        hold: bool,
    ) -> Result<Rife> {
        Self::new_with_options(
            owner,
            manifest,
            manifest_sha256,
            size,
            Some(source),
            budget,
            RifeOptions {
                hold,
                ..RifeOptions::default()
            },
        )
    }

    /// Loads RIFE 4.26 with explicit [`RifeOptions`] (pruning dead `block4` channels, fused YUV input,
    /// and fused 4:2:0 output when width is a multiple of 4), sharing a single scratch pool across all
    /// six neural plans and batch-uploading weights/parameters when a transfer queue is available.
    pub fn new_with_options(
        owner: Arc<dyn DeviceOwner>,
        manifest: &Path,
        manifest_sha256: &[u8; 32],
        size: [u32; 2],
        source: Option<(vk::Buffer, u64)>,
        budget: u64,
        options: RifeOptions,
    ) -> Result<Rife> {
        Self::new_with_options_and_bank(
            owner,
            manifest,
            manifest_sha256,
            size,
            source,
            budget,
            options,
            None,
        )
    }

    /// Same as [`Rife::new_with_options`], optionally reusing a caller-supplied [`PipelineBank`]
    /// so shared neural shaders stay deduplicated and avoid re-probing the pipeline cache.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_options_and_bank(
        owner: Arc<dyn DeviceOwner>,
        manifest: &Path,
        manifest_sha256: &[u8; 32],
        size: [u32; 2],
        source: Option<(vk::Buffer, u64)>,
        budget: u64,
        options: RifeOptions,
        shared_bank: Option<Arc<PipelineBank>>,
    ) -> Result<Rife> {
        let [src_w, src_h] = size;
        if src_w == 0 || src_h == 0 || src_w > 16384 || src_h > 16384 {
            return Err(inv("picture size"));
        }
        let internal_scale = resolve_internal_scale(size, options.internal_scale)?;
        if internal_scale == 2 && !options.fused_frame_in {
            return Err(inv("internal_scale=2 requires fused_frame_in"));
        }
        let source_size = size;
        let internal_size = [
            src_w.div_ceil(internal_scale),
            src_h.div_ceil(internal_scale),
        ];
        let [w, h] = internal_size;
        let quads = |a: u32, b: u32| u64::from(a) * u64::from(b) * 16;
        let fused_frame_out =
            options.fused_frame_out && !options.canvas_only && src_w.is_multiple_of(4);
        let enable_ext = options.tmu_input || options.canvas_only || internal_scale > 1;
        let source_buf = if options.fused_frame_in {
            vk::Buffer::null()
        } else {
            let Some((buf, bytes)) = source else {
                return Err(inv("unfused RIFE requires a source buffer"));
            };
            if bytes != quads(w, h) {
                return Err(inv("source buffer is not the picture's size"));
            }
            buf
        };
        let read = |p: &Path| {
            let e = |e: std::io::Error| inv(format!("{}: {e}", p.display()));
            // Checked before opening: a FIFO would block, a huge file would be read whole before its hash fails.
            let m = std::fs::metadata(p).map_err(e)?;
            if !m.is_file() || m.len() > MAX_FILE {
                return Err(inv(format!(
                    "{}: not a regular file of at most 64 MiB",
                    p.display()
                )));
            }
            std::fs::read(p).map_err(e)
        };
        let parts = parse_manifest(&read(manifest)?, manifest_sha256)?;
        let dir = manifest.parent().unwrap_or(Path::new("."));
        let load = |p: &Part| Model::parse(&read(&dir.join(&p.file))?, &p.sha256);
        let (pw, ph) = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
        // The generic loop is 80-300 times slower than the packed variants: no int8, no RIFE.
        Plan::probe(&*owner)?;
        let bank = match shared_bank {
            Some(b) => b,
            None => Arc::new(PipelineBank::new(owner.clone())?),
        };

        let head_model = load(&parts[0])?;
        let head_prep = Plan::prepare(
            &*owner,
            &head_model,
            [pw, ph],
            Precision::Int8,
            budget,
            true,
        )?;
        let head_in_idx = head_prep.layout.buffer_of[0];
        if head_prep.input_shape != [3, ph, pw]
            || head_prep.input_packed
            || head_in_idx == usize::MAX
            || head_in_idx == head_prep.output_idx
            || head_prep.layout.buffer_bytes[head_in_idx] != quads(pw, ph)
            || head_prep.output_size != [16, ph / 2 + 1, pw / 2 + 1]
        {
            return Err(inv("head: plan shapes differ from the passes"));
        }

        let mut block_preps = Vec::with_capacity(5);
        let mut block_pad32 = [false; 5];
        for (i, &s) in SCALES.iter().enumerate() {
            let (gw, gh) = (pw / s, ph / s);
            let mut model = load(&parts[1 + i])?;
            let expected_cout = if i == 4 && !options.keep_block4_feat {
                model.prune_block4_feat()?;
                80
            } else {
                208
            };
            let prep =
                Plan::prepare_pad32(&*owner, &model, [gw, gh], Precision::Int8, budget, false)?;
            let cin = rife_wgsl::kinds(i).len() as u32;
            let input_cin = if prep.pad_input_32 { 32 } else { cin };
            if !prep.input_packed
                || prep.input_shape != [cin, gh, gw]
                || prep.layout.buffer_bytes[prep.layout.packed_of[0]]
                    != u64::from(gw * gh * input_cin)
                || prep.output_size != [expected_cout, gh / 4 + 1, gw / 4 + 1]
            {
                return Err(inv(format!(
                    "block {i}: plan shapes differ from the passes"
                )));
            }
            block_pad32[i] = prep.pad_input_32;
            block_preps.push(prep);
        }

        // Assign all transient activation buffers across head + 5 blocks to shared ScratchPool slots
        // sorted largest-first per plan so slot `k` covers every plan's `k`-th largest transient.
        let mut head_scratch: Vec<(usize, u64)> = head_prep
            .layout
            .buffer_bytes
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx != head_in_idx && idx != head_prep.output_idx)
            .map(|(idx, &sz)| (idx, sz))
            .collect();
        head_scratch.sort_by_key(|a| std::cmp::Reverse(a.1));

        let mut block_scratches: Vec<Vec<(usize, u64)>> = Vec::with_capacity(5);
        let mut max_slots = head_scratch.len();
        for prep in &block_preps {
            let mut s: Vec<(usize, u64)> = prep
                .layout
                .buffer_bytes
                .iter()
                .enumerate()
                .filter(|&(idx, _)| idx != prep.output_idx)
                .map(|(idx, &sz)| (idx, sz))
                .collect();
            s.sort_by_key(|a| std::cmp::Reverse(a.1));
            max_slots = max_slots.max(s.len());
            block_scratches.push(s);
        }

        let mut scratch_sizes = vec![0u64; max_slots];
        for (slot, &(_, sz)) in head_scratch.iter().enumerate() {
            scratch_sizes[slot] = scratch_sizes[slot].max(sz);
        }
        for s in &block_scratches {
            for (slot, &(_, sz)) in s.iter().enumerate() {
                scratch_sizes[slot] = scratch_sizes[slot].max(sz);
            }
        }

        let d = owner.device();
        let limits = owner.limits();
        let mut used = 0u64;
        let mut scratch = ScratchPool::new_unallocated(
            owner.clone(),
            &scratch_sizes,
            limits.max_storage_buffer_range,
            &mut used,
        )?;

        let mut owned_weights = OwnedBufs::new(owner.clone());
        let mut owned_block_outs = OwnedBufs::new(owner.clone());
        let create_checked = |bytes: u64, dest: &mut OwnedBufs, used: &mut u64| -> Result<()> {
            let buf = create_buffer(d, bytes)?;
            dest.bufs.push((buf, vk::DeviceMemory::null()));
            let req = unsafe { d.get_buffer_memory_requirements(buf) };
            if req.size > u64::from(limits.max_storage_buffer_range) {
                return Err(inv(
                    "a RIFE buffer exceeds the storage buffer range of the device",
                ));
            }
            *used = used.saturating_add(req.size);
            Ok(())
        };

        create_checked(
            head_prep.blob.len() as u64 * 4,
            &mut owned_weights,
            &mut used,
        )?;
        for prep in &block_preps {
            create_checked(
                prep.layout.buffer_bytes[prep.output_idx],
                &mut owned_block_outs,
                &mut used,
            )?;
            create_checked(prep.blob.len() as u64 * 4, &mut owned_weights, &mut used)?;
        }

        let feat_bytes = head_prep.layout.buffer_bytes[head_prep.output_idx];
        let feat1_bytes = if options.tmu_input { 0 } else { feat_bytes };
        let out_bytes = if options.canvas_only {
            0
        } else if fused_frame_out {
            crate::FrameOut::layout(source_size, true).1
        } else {
            quads(w, h)
        };
        let coarse_bytes = if enable_ext {
            let s = crate::rife_wgsl::coarse_flow_step(pw, ph);
            u64::from((pw / 8).div_ceil(s)) * u64::from((ph / 8).div_ceil(s)) * 32
        } else {
            0
        };
        let mut rife_bufs = OwnedBufs::new(owner.clone());
        let aux_sizes: Vec<u64> = [
            quads(pw, ph),
            quads(pw, ph),
            feat_bytes,
            feat1_bytes,
            out_bytes,
        ]
        .into_iter()
        .chain(parts[1..].iter().map(|p| p.params.len() as u64 * 4))
        .chain([
            quads(pw / 8, ph / 8) * 4,
            quads(pw / 32, ph / 32),
            coarse_bytes,
        ])
        .collect();
        for (idx, bytes) in aux_sizes.into_iter().enumerate() {
            if bytes == 0 && (idx == OUT || idx == COARSE || idx == FEAT + 1) {
                rife_bufs
                    .bufs
                    .push((vk::Buffer::null(), vk::DeviceMemory::null()));
            } else {
                create_checked(bytes, &mut rife_bufs, &mut used)?;
            }
        }

        struct TmuImgGuard {
            owner: Arc<dyn DeviceOwner>,
            pic: [VkImg; 2],
            feat: [VkImg; 2],
        }
        impl Drop for TmuImgGuard {
            fn drop(&mut self) {
                let d = self.owner.device();
                for im in self.pic.iter_mut().chain(self.feat.iter_mut()) {
                    im.destroy(d);
                }
            }
        }
        let mut tmu_imgs = TmuImgGuard {
            owner: owner.clone(),
            pic: [VkImg::null(), VkImg::null()],
            feat: [VkImg::null(), VkImg::null()],
        };
        if options.tmu_input {
            let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED;
            for img in &mut tmu_imgs.pic {
                *img = VkImg::create(
                    &*owner,
                    pw,
                    ph,
                    vk::Format::R8G8B8A8_UNORM,
                    usage,
                    &mut used,
                )?;
            }
            for img in &mut tmu_imgs.feat {
                *img = VkImg::create(
                    &*owner,
                    pw,
                    ph,
                    vk::Format::R16G16B16A16_SFLOAT,
                    usage,
                    &mut used,
                )?;
            }
        }

        if used > budget {
            return Err(Error::TooLarge {
                needed: used,
                budget,
            });
        }

        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        scratch.allocate(&local)?;
        for &mut (buf, ref mut mem) in &mut owned_block_outs.bufs {
            *mem = allocate_for(&*owner, buf, &local)?;
        }
        for i in [RGB, RGB + 1, FEAT, FEAT + 1, OUT, FIT, HOLD, COARSE] {
            if rife_bufs.bufs[i].0 != vk::Buffer::null() {
                rife_bufs.bufs[i].1 = allocate_for(&*owner, rife_bufs.bufs[i].0, &local)?;
            }
        }

        let blob_bytes = |blob: &[u32]| unsafe {
            std::slice::from_raw_parts(blob.as_ptr().cast::<u8>(), blob.len() * 4)
        };
        let param_bytes = |p: &Part| unsafe {
            std::slice::from_raw_parts(p.params.as_ptr().cast::<u8>(), p.params.len() * 4)
        };
        if owner.transfer_queue().is_some() {
            for &mut (buf, ref mut mem) in &mut owned_weights.bufs {
                *mem = allocate_for(&*owner, buf, &local)?;
            }
            for i in 0..5 {
                rife_bufs.bufs[PRM + i].1 =
                    allocate_for(&*owner, rife_bufs.bufs[PRM + i].0, &local)?;
            }
            let mut batch = UploadBatch::new();
            batch.push(owned_weights.bufs[0].0, blob_bytes(&head_prep.blob));
            for (i, prep) in block_preps.iter().enumerate() {
                batch.push(owned_weights.bufs[1 + i].0, blob_bytes(&prep.blob));
            }
            for (i, p) in parts[1..].iter().enumerate() {
                batch.push(rife_bufs.bufs[PRM + i].0, param_bytes(p));
            }
            batch.execute(&*owner)?;
        } else {
            owned_weights.bufs[0].1 = crate::exec::upload_initial(
                &*owner,
                owned_weights.bufs[0].0,
                blob_bytes(&head_prep.blob),
            )?;
            for (i, prep) in block_preps.iter().enumerate() {
                owned_weights.bufs[1 + i].1 = crate::exec::upload_initial(
                    &*owner,
                    owned_weights.bufs[1 + i].0,
                    blob_bytes(&prep.blob),
                )?;
            }
            for (i, p) in parts[1..].iter().enumerate() {
                rife_bufs.bufs[PRM + i].1 = crate::exec::upload_initial(
                    &*owner,
                    rife_bufs.bufs[PRM + i].0,
                    param_bytes(p),
                )?;
            }
        }

        let unfused_head =
            std::env::var_os("RPV_RIFE_UNFUSED_HEAD").as_deref() == Some(std::ffi::OsStr::new("1"));
        let head_has_scratch = |idx: usize| head_scratch.iter().any(|&(s_idx, _)| s_idx == idx);
        let can_fuse_head0 = options.fused_frame_in
            && internal_scale == 1
            && !unfused_head
            && head_prep.generic == 0
            && matches!(
                head_model.nodes.first().map(|n| &n.op),
                Some(crate::Op::Conv2d {
                    cin: 3,
                    cout: 16,
                    k: 3,
                    stride: 2,
                    pad: 1,
                    dilation: 1,
                    groups: 1
                })
            )
            && matches!(
                head_model.nodes.get(1).map(|n| &n.op),
                Some(crate::Op::Act(crate::Activation::Lrelu(_)))
            )
            && head_prep.step_count() >= 3
            && head_prep.step_src_buf(1).is_none()
            && head_prep.step_pdst_and_conv_push(0).is_some_and(
                |(dst_idx, [w_off, b_off, _, _])| {
                    head_has_scratch(dst_idx) && w_off.is_multiple_of(4) && b_off.is_multiple_of(4)
                },
            );
        let head_start = usize::from(can_fuse_head0);

        let scratch = Arc::new(scratch);
        let head_wt = owned_weights.bufs.remove(0);
        let head_wt_buf = head_wt.0;
        let mut head_bindings =
            vec![[vk::Buffer::null(); 2]; head_prep.layout.buffer_bytes.len() + 1];
        head_bindings[head_prep.weights] = [head_wt_buf, head_wt_buf];
        head_bindings[head_in_idx] = [rife_bufs.bufs[RGB].0, rife_bufs.bufs[RGB + 1].0];
        head_bindings[head_prep.output_idx] = if options.tmu_input {
            [rife_bufs.bufs[FEAT].0, rife_bufs.bufs[FEAT].0]
        } else {
            [rife_bufs.bufs[FEAT].0, rife_bufs.bufs[FEAT + 1].0]
        };
        for (slot, &(idx, _)) in head_scratch.iter().enumerate() {
            let b = scratch.buffer(slot);
            head_bindings[idx] = [b, b];
        }
        let head0_meta = if can_fuse_head0 {
            head_prep
                .step_pdst_and_conv_push(0)
                .map(|(dst_idx, push4)| (head_bindings[dst_idx][0], push4))
        } else {
            None
        };
        let head = Plan::finalize(
            owner.clone(),
            bank.clone(),
            Some(scratch.clone()),
            head_prep,
            head_bindings,
            vec![head_wt],
            0,
        )?;

        let mut blocks = Vec::with_capacity(5);
        for (i, prep) in block_preps.into_iter().enumerate() {
            let out_pair = owned_block_outs.bufs.remove(0);
            let wt_pair = owned_weights.bufs.remove(0);
            let mut bindings = vec![[vk::Buffer::null(); 2]; prep.layout.buffer_bytes.len() + 1];
            bindings[prep.weights] = [wt_pair.0, wt_pair.0];
            bindings[prep.output_idx] = [out_pair.0, out_pair.0];
            for (slot, &(idx, _)) in block_scratches[i].iter().enumerate() {
                let b = scratch.buffer(slot);
                bindings[idx] = [b, b];
            }
            let plan = Plan::finalize(
                owner.clone(),
                bank.clone(),
                Some(scratch.clone()),
                prep,
                bindings,
                vec![out_pair, wt_pair],
                0,
            )?;
            blocks.push(plan);
        }

        let hold_flags = u32::from(options.hold) | (u32::from(!options.keep_block4_feat) << 1);
        let (uv_init, _) = crate::FrameOut::layout(source_size, false);
        let half = 0.5f32.to_bits();
        let zero_f = 0.0f32.to_bits();
        let mut words = [
            w,
            h,
            pw,
            ph,
            0,
            hold_flags,
            0,
            0,
            0,
            (uv_init / 4) as u32,
            half,
            zero_f,
        ]
        .into_iter()
        .flat_map(|x| x.to_le_bytes());
        let push_init: [u8; PUSH_BYTES] = std::array::from_fn(|_| words.next().unwrap());

        let (head_steps, block_steps) = (
            head.steps(),
            blocks.iter().map(Plan::steps).collect::<Vec<_>>(),
        );
        let (steps, push_steps) = step_list_full(
            head_start,
            head_steps,
            block_steps.try_into().unwrap(),
            options.hold,
            !options.canvas_only,
        );
        let g = |a: u32, b: u32| [a.div_ceil(8), b.div_ceil(8), 1];

        let mut r = Rife {
            owner: owner.clone(),
            head,
            blocks,
            buffers: std::mem::take(&mut rife_bufs.bufs),
            pipelines: Vec::with_capacity(10),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::with_capacity(10),
            yuv_in: None,
            tmu: None,
            ext: None,
            head_start,
            fused_frame_out,
            canvas_only: options.canvas_only,
            internal_scale,
            source_size,
            ten: false,
            groups: std::iter::once(g(pw, ph))
                .chain(SCALES.iter().map(|&s| g(pw / s, ph / s)))
                .chain([
                    if fused_frame_out {
                        [w.div_ceil(16), h.div_ceil(8), 1]
                    } else {
                        g(w, h)
                    },
                    [pw / 8, ph / 8, 1],
                    g(pw / 32, ph / 32),
                    g(pw / 32, ph / 32),
                ])
                .collect(),
            steps,
            push_steps,
            push: push_init,
            pan: RifePanParams::default(),
            size: internal_size,
            feat_bytes,
            allocated: used,
            cache: Cache::default(),
        };

        unsafe {
            let bindings: Vec<_> = (0..BINDINGS)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            r.set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            r.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[r.set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(PUSH_BYTES as u32)]),
                None,
            )?;
            let mut batch_passes = Vec::with_capacity(10);
            let mut batch_words = Vec::with_capacity(10);
            for (pass, &code) in PASSES.iter().enumerate().take(10usize) {
                let selected = match pass {
                    0 if options.fused_frame_in || options.tmu_input => None,
                    1..=5 if options.tmu_input => None,
                    p @ 2..=5 if block_pad32[p - 1] => Some(PASSES[10 + p]),
                    6 if options.canvas_only => None,
                    6 if fused_frame_out => Some(PASSES[11]),
                    8 | 9 if !options.hold => None,
                    _ => Some(code),
                };
                if let Some(spv) = selected {
                    batch_passes.push(pass);
                    batch_words.push(crate::decode_spv(spv)?);
                }
            }
            let specs: Vec<rpv_image_vk::production::ComputePipelineSpec<'_>> = batch_words
                .iter()
                .map(|words| rpv_image_vk::production::ComputePipelineSpec {
                    layout: r.layout,
                    words,
                    entry: c"main",
                    flags: vk::PipelineCreateFlags::empty(),
                    required_subgroup_size: None,
                })
                .collect();
            let compiled = rpv_image_vk::production::compile_compute_pipelines_cached(
                &*r.owner, &specs, false,
            )?;
            r.pipelines.resize(10, vk::Pipeline::null());
            for (pass, pipe) in batch_passes.into_iter().zip(compiled) {
                r.pipelines[pass] = pipe;
            }

            let active_std_passes = (0..10usize)
                .filter(|&p| r.pipelines[p] != vk::Pipeline::null())
                .count() as u32;
            let sets_count = 2 * active_std_passes;
            r.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(sets_count.max(1))
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count((sets_count * BINDINGS).max(1))]),
                None,
            )?;

            for pass in 0..10usize {
                if r.pipelines[pass] == vk::Pipeline::null() {
                    r.sets.push([vk::DescriptorSet::null(); 2]);
                    continue;
                }
                let mut pair = [vk::DescriptorSet::null(); 2];
                for (k, set) in pair.iter_mut().enumerate() {
                    *set = d.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(r.pool)
                            .set_layouts(&[r.set_layout]),
                    )?[0];
                    // Slot k holds the newest picture, 1 - k the previous one.
                    let b = |i: usize| r.buffers[i].0;
                    let mut of = vec![(0, b(RGB + 1 - k)), (1, b(RGB + k))];
                    let outputs = |n: usize| (0..n).map(|j| (4 + j as u32, r.blocks[j].output().0));
                    match pass {
                        0 => of = vec![(11, source_buf), (10, b(RGB + k))],
                        6 => of.extend(outputs(5).chain([(2, b(FIT)), (3, b(HOLD)), (10, b(OUT))])),
                        7 => of.extend(outputs(5).chain([(10, b(FIT))])),
                        8 => of = vec![(2, b(FIT)), (10, b(HOLD))],
                        9 => of = vec![(10, b(HOLD))],
                        _ => {
                            let i = pass - 1;
                            of.extend([(2, b(FEAT + 1 - k)), (3, b(FEAT + k))]);
                            of.extend(
                                outputs(i).chain([(9, b(PRM + i)), (10, r.blocks[i].input().0)]),
                            );
                        }
                    }
                    let infos: Vec<_> = of
                        .iter()
                        .map(|&(_, buffer)| {
                            vk::DescriptorBufferInfo::default()
                                .buffer(buffer)
                                .range(vk::WHOLE_SIZE)
                        })
                        .collect();
                    let writes: Vec<_> = of
                        .iter()
                        .zip(&infos)
                        .map(|(&(binding, _), info)| {
                            vk::WriteDescriptorSet::default()
                                .dst_set(*set)
                                .dst_binding(binding)
                                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                                .buffer_info(std::slice::from_ref(info))
                        })
                        .collect();
                    d.update_descriptor_sets(&writes, &[]);
                }
                r.sets.push(pair);
            }

            if options.fused_frame_in {
                let image = vk::DescriptorType::SAMPLED_IMAGE;
                let storage = vk::DescriptorType::STORAGE_BUFFER;
                let mut yuv_bindings = vec![
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(0)
                        .descriptor_type(image)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE),
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(1)
                        .descriptor_type(image)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE),
                ];
                if head0_meta.is_some() {
                    yuv_bindings.extend([
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(2)
                            .descriptor_type(storage)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE),
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(3)
                            .descriptor_type(storage)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE),
                    ]);
                }
                yuv_bindings.push(
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(10)
                        .descriptor_type(storage)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE),
                );
                if options.tmu_input {
                    yuv_bindings.push(
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(12)
                            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE),
                    );
                }
                let set_layout = d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&yuv_bindings),
                    None,
                )?;
                let push_len = if head0_meta.is_some() {
                    PUSH_BYTES_YUV_HEAD0
                } else {
                    PUSH_BYTES_YUV
                };
                let groups = if head0_meta.is_some() {
                    [(pw / 2).div_ceil(16), (ph / 2).div_ceil(8), 1]
                } else {
                    [pw.div_ceil(8), ph.div_ceil(8), 1]
                };
                let mut yuv = YuvInputPass {
                    owner: owner.clone(),
                    pipeline: vk::Pipeline::null(),
                    set_layout,
                    layout: vk::PipelineLayout::null(),
                    pool: vk::DescriptorPool::null(),
                    sets: [[vk::DescriptorSet::null(); FRAME_IN_SETS]; 2],
                    next: [0; 2],
                    pending_views: None,
                    pending_layout: vk::ImageLayout::GENERAL,
                    push: [0u8; PUSH_BYTES_YUV_HEAD0],
                    push_len,
                    groups,
                };
                yuv.push[..32].copy_from_slice(&r.push[..32]);
                if let Some((_, push4)) = head0_meta {
                    for (i, &w) in push4.iter().enumerate() {
                        yuv.push[PUSH_BYTES_YUV + 4 * i..PUSH_BYTES_YUV + 4 * (i + 1)]
                            .copy_from_slice(&w.to_le_bytes());
                    }
                }
                yuv.layout = d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[yuv.set_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(push_len as u32)]),
                    None,
                )?;
                let pass_spv = match (head0_meta.is_some(), options.tmu_input) {
                    (true, true) => PASSES[PASS_COLOUR_YUV_HEAD0_TMU],
                    (true, false) => PASSES[16],
                    (false, true) => PASSES[PASS_COLOUR_YUV_TMU],
                    (false, false) => PASSES[10],
                };
                let yuv_words = crate::decode_spv(pass_spv)?;
                yuv.pipeline = rpv_image_vk::production::compile_compute_pipelines_cached(
                    &*r.owner,
                    &[rpv_image_vk::production::ComputePipelineSpec {
                        layout: yuv.layout,
                        words: &yuv_words,
                        entry: c"main",
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    }],
                    false,
                )?[0];
                let yuv_sets = 2 * FRAME_IN_SETS as u32;
                let storage_per_set = if head0_meta.is_some() { 3 } else { 1 };
                let mut pool_sizes = vec![
                    vk::DescriptorPoolSize::default()
                        .ty(image)
                        .descriptor_count(2 * yuv_sets),
                    vk::DescriptorPoolSize::default()
                        .ty(storage)
                        .descriptor_count(storage_per_set * yuv_sets),
                ];
                if options.tmu_input {
                    pool_sizes.push(
                        vk::DescriptorPoolSize::default()
                            .ty(vk::DescriptorType::STORAGE_IMAGE)
                            .descriptor_count(yuv_sets),
                    );
                }
                yuv.pool = d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(yuv_sets)
                        .pool_sizes(&pool_sizes),
                    None,
                )?;
                let alloc = d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(yuv.pool)
                        .set_layouts(&vec![yuv.set_layout; yuv_sets as usize]),
                )?;
                let mut it = alloc.into_iter();
                for (k, slot_sets) in yuv.sets.iter_mut().enumerate() {
                    let info_rgb = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[RGB + k].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_wt = [vk::DescriptorBufferInfo::default()
                        .buffer(head_wt_buf)
                        .range(vk::WHOLE_SIZE)];
                    let info_head0 = head0_meta.map(|(buf, _)| {
                        [vk::DescriptorBufferInfo::default()
                            .buffer(buf)
                            .range(vk::WHOLE_SIZE)]
                    });
                    let info_pic_tex = options.tmu_input.then(|| {
                        [vk::DescriptorImageInfo::default()
                            .image_view(tmu_imgs.pic[k].view)
                            .image_layout(vk::ImageLayout::GENERAL)]
                    });
                    for s in slot_sets.iter_mut() {
                        *s = it.next().unwrap();
                        let mut w = vec![
                            vk::WriteDescriptorSet::default()
                                .dst_set(*s)
                                .dst_binding(10)
                                .descriptor_type(storage)
                                .buffer_info(&info_rgb),
                        ];
                        if let Some(ref info_h0) = info_head0 {
                            w.push(
                                vk::WriteDescriptorSet::default()
                                    .dst_set(*s)
                                    .dst_binding(2)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_wt),
                            );
                            w.push(
                                vk::WriteDescriptorSet::default()
                                    .dst_set(*s)
                                    .dst_binding(3)
                                    .descriptor_type(storage)
                                    .buffer_info(info_h0),
                            );
                        }
                        if let Some(ref ip) = info_pic_tex {
                            w.push(
                                vk::WriteDescriptorSet::default()
                                    .dst_set(*s)
                                    .dst_binding(12)
                                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                                    .image_info(ip),
                            );
                        }
                        d.update_descriptor_sets(&w, &[]);
                    }
                }
                r.yuv_in = Some(yuv);
            }

            let make_sampler = |owner: &dyn DeviceOwner| -> Result<vk::Sampler> {
                Ok(owner.device().create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .unnormalized_coordinates(false),
                    None,
                )?)
            };
            let make_pass_set = |owner: &dyn DeviceOwner,
                                 spv: &[u8],
                                 spec: &[(u32, vk::DescriptorType)],
                                 push_bytes: usize,
                                 set_count: u32|
             -> Result<PassSet> {
                let d = owner.device();
                let mut ps = PassSet::empty();
                let res = (|| -> Result<()> {
                    let bindings: Vec<_> = spec
                        .iter()
                        .map(|&(b, ty)| {
                            vk::DescriptorSetLayoutBinding::default()
                                .binding(b)
                                .descriptor_type(ty)
                                .descriptor_count(1)
                                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        })
                        .collect();
                    ps.set_layout = d.create_descriptor_set_layout(
                        &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                        None,
                    )?;
                    ps.layout = d.create_pipeline_layout(
                        &vk::PipelineLayoutCreateInfo::default()
                            .set_layouts(&[ps.set_layout])
                            .push_constant_ranges(&[vk::PushConstantRange::default()
                                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                                .size(push_bytes as u32)]),
                        None,
                    )?;
                    let words = crate::decode_spv(spv)?;
                    ps.pipeline = rpv_image_vk::production::compile_compute_pipelines_cached(
                        owner,
                        &[rpv_image_vk::production::ComputePipelineSpec {
                            layout: ps.layout,
                            words: &words,
                            entry: c"main",
                            flags: vk::PipelineCreateFlags::empty(),
                            required_subgroup_size: None,
                        }],
                        false,
                    )?[0];
                    let mut counts: std::collections::HashMap<vk::DescriptorType, u32> =
                        std::collections::HashMap::new();
                    for &(_, ty) in spec {
                        *counts.entry(ty).or_default() += set_count;
                    }
                    let pool_sizes: Vec<_> = counts
                        .into_iter()
                        .map(|(ty, descriptor_count)| {
                            vk::DescriptorPoolSize::default()
                                .ty(ty)
                                .descriptor_count(descriptor_count)
                        })
                        .collect();
                    ps.pool = d.create_descriptor_pool(
                        &vk::DescriptorPoolCreateInfo::default()
                            .max_sets(set_count)
                            .pool_sizes(&pool_sizes),
                        None,
                    )?;
                    ps.sets = d.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(ps.pool)
                            .set_layouts(&vec![ps.set_layout; set_count as usize]),
                    )?;
                    Ok(())
                })();
                if let Err(e) = res {
                    ps.destroy(d);
                    return Err(e);
                }
                Ok(ps)
            };

            if options.tmu_input {
                let samp = make_sampler(&*owner)?;
                r.tmu = Some(TmuResources {
                    owner: owner.clone(),
                    pic_imgs: std::mem::replace(&mut tmu_imgs.pic, [VkImg::null(), VkImg::null()]),
                    feat_imgs: std::mem::replace(
                        &mut tmu_imgs.feat,
                        [VkImg::null(), VkImg::null()],
                    ),
                    sampler: samp,
                    feat_to_tex: PassSet::empty(),
                    colour_tmu: PassSet::empty(),
                    input_set_layout: vk::DescriptorSetLayout::null(),
                    input_layout: vk::PipelineLayout::null(),
                    input_pool: vk::DescriptorPool::null(),
                    input_pipelines: [vk::Pipeline::null(); 5],
                    input_sets: [[vk::DescriptorSet::null(); 2]; 5],
                });
                let tmu = r.tmu.as_mut().unwrap();
                let storage = vk::DescriptorType::STORAGE_BUFFER;
                let s_img = vk::DescriptorType::SAMPLED_IMAGE;
                let st_img = vk::DescriptorType::STORAGE_IMAGE;
                tmu.feat_to_tex = make_pass_set(
                    &*owner,
                    PASSES[PASS_FEAT_TO_TEX],
                    &[(2, storage), (12, st_img)],
                    PUSH_BYTES,
                    2,
                )?;
                for k in 0..2usize {
                    let bi = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[FEAT].0)
                        .range(vk::WHOLE_SIZE)];
                    let ii = [vk::DescriptorImageInfo::default()
                        .image_view(tmu.feat_imgs[k].view)
                        .image_layout(vk::ImageLayout::GENERAL)];
                    d.update_descriptor_sets(
                        &[
                            vk::WriteDescriptorSet::default()
                                .dst_set(tmu.feat_to_tex.sets[k])
                                .dst_binding(2)
                                .descriptor_type(storage)
                                .buffer_info(&bi),
                            vk::WriteDescriptorSet::default()
                                .dst_set(tmu.feat_to_tex.sets[k])
                                .dst_binding(12)
                                .descriptor_type(st_img)
                                .image_info(&ii),
                        ],
                        &[],
                    );
                }
                if !options.fused_frame_in {
                    tmu.colour_tmu = make_pass_set(
                        &*owner,
                        PASSES[PASS_COLOUR_TMU],
                        &[(10, storage), (11, storage), (12, st_img)],
                        PUSH_BYTES,
                        2,
                    )?;
                    let src_bi = [vk::DescriptorBufferInfo::default()
                        .buffer(source_buf)
                        .range(vk::WHOLE_SIZE)];
                    for k in 0..2usize {
                        let dst_bi = [vk::DescriptorBufferInfo::default()
                            .buffer(r.buffers[RGB + k].0)
                            .range(vk::WHOLE_SIZE)];
                        let ii = [vk::DescriptorImageInfo::default()
                            .image_view(tmu.pic_imgs[k].view)
                            .image_layout(vk::ImageLayout::GENERAL)];
                        d.update_descriptor_sets(
                            &[
                                vk::WriteDescriptorSet::default()
                                    .dst_set(tmu.colour_tmu.sets[k])
                                    .dst_binding(10)
                                    .descriptor_type(storage)
                                    .buffer_info(&dst_bi),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(tmu.colour_tmu.sets[k])
                                    .dst_binding(11)
                                    .descriptor_type(storage)
                                    .buffer_info(&src_bi),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(tmu.colour_tmu.sets[k])
                                    .dst_binding(12)
                                    .descriptor_type(st_img)
                                    .image_info(&ii),
                            ],
                            &[],
                        );
                    }
                }
                let mut in_bindings = Vec::with_capacity(12);
                for b in 0..4u32 {
                    in_bindings.push(
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(b)
                            .descriptor_type(s_img)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE),
                    );
                }
                for b in [4u32, 5, 6, 7, 9, 10] {
                    in_bindings.push(
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(b)
                            .descriptor_type(storage)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE),
                    );
                }
                in_bindings.push(
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(12)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE),
                );
                tmu.input_set_layout = d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&in_bindings),
                    None,
                )?;
                tmu.input_layout = d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[tmu.input_set_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(PUSH_BYTES as u32)]),
                    None,
                )?;
                let mut in_words = Vec::with_capacity(5);
                for i in 0..5usize {
                    let spv = if i > 0 && block_pad32[i] {
                        PASSES[PASS_INPUT1_TMU_P32 + i - 1]
                    } else {
                        PASSES[PASS_INPUT0_TMU + i]
                    };
                    in_words.push(crate::decode_spv(spv)?);
                }
                let specs: Vec<_> = in_words
                    .iter()
                    .map(|words| rpv_image_vk::production::ComputePipelineSpec {
                        layout: tmu.input_layout,
                        words,
                        entry: c"main",
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    })
                    .collect();
                let pipes = rpv_image_vk::production::compile_compute_pipelines_cached(
                    &*r.owner, &specs, false,
                )?;
                tmu.input_pipelines.copy_from_slice(&pipes);
                tmu.input_pool = d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(10)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(s_img)
                                .descriptor_count(40),
                            vk::DescriptorPoolSize::default()
                                .ty(storage)
                                .descriptor_count(60),
                            vk::DescriptorPoolSize::default()
                                .ty(vk::DescriptorType::SAMPLER)
                                .descriptor_count(10),
                        ]),
                    None,
                )?;
                let alloc = d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(tmu.input_pool)
                        .set_layouts(&[tmu.input_set_layout; 10]),
                )?;
                let samp_info = [vk::DescriptorImageInfo::default().sampler(tmu.sampler)];
                for i in 0..5usize {
                    for k in 0..2usize {
                        let set = alloc[i * 2 + k];
                        tmu.input_sets[i][k] = set;
                        let imgs = [
                            (0u32, tmu.pic_imgs[1 - k].view),
                            (1u32, tmu.pic_imgs[k].view),
                            (2u32, tmu.feat_imgs[1 - k].view),
                            (3u32, tmu.feat_imgs[k].view),
                        ];
                        let img_infos: Vec<_> = imgs
                            .iter()
                            .map(|&(_, v)| {
                                [vk::DescriptorImageInfo::default()
                                    .image_view(v)
                                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
                            })
                            .collect();
                        let bufs: Vec<(u32, vk::Buffer)> = (0..i)
                            .map(|j| (4 + j as u32, r.blocks[j].output().0))
                            .chain([(9u32, r.buffers[PRM + i].0), (10u32, r.blocks[i].input().0)])
                            .collect();
                        let buf_infos: Vec<_> = bufs
                            .iter()
                            .map(|&(_, buf)| {
                                [vk::DescriptorBufferInfo::default()
                                    .buffer(buf)
                                    .range(vk::WHOLE_SIZE)]
                            })
                            .collect();
                        let mut writes: Vec<_> = imgs
                            .iter()
                            .zip(&img_infos)
                            .map(|(&(b, _), info)| {
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(b)
                                    .descriptor_type(s_img)
                                    .image_info(info)
                            })
                            .collect();
                        writes.extend(bufs.iter().zip(&buf_infos).map(|(&(b, _), info)| {
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(b)
                                .descriptor_type(storage)
                                .buffer_info(info)
                        }));
                        writes.push(
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(12)
                                .descriptor_type(vk::DescriptorType::SAMPLER)
                                .image_info(&samp_info),
                        );
                        d.update_descriptor_sets(&writes, &[]);
                    }
                }
            }

            if enable_ext {
                let samp = make_sampler(&*r.owner)?;
                let s_img = vk::DescriptorType::SAMPLED_IMAGE;
                let st_img = vk::DescriptorType::STORAGE_IMAGE;
                let storage = vk::DescriptorType::STORAGE_BUFFER;
                let sampler_ty = vk::DescriptorType::SAMPLER;
                let mut gen_spec = vec![(0, s_img), (1, s_img), (2, s_img), (10, storage)];
                if options.tmu_input {
                    gen_spec.push((12, st_img));
                }
                let ext = ExtResources {
                    owner: owner.clone(),
                    sampler: samp,
                    colour_general: make_pass_set(
                        &*r.owner,
                        PASSES[if options.tmu_input {
                            PASS_COLOUR_GENERAL_TMU
                        } else {
                            PASS_COLOUR_GENERAL
                        }],
                        &gen_spec,
                        PUSH_BYTES_GENERAL,
                        (2 * FRAME_IN_SETS) as u32,
                    )?,
                    pending_general: None,
                    extract_s8: make_pass_set(
                        &*r.owner,
                        PASSES[PASS_EXTRACT_S8_FLOW],
                        &[
                            (0, storage),
                            (1, storage),
                            (4, storage),
                            (5, storage),
                            (10, storage),
                        ],
                        PUSH_BYTES,
                        2,
                    )?,
                    final_canvas_fp32: make_pass_set(
                        &*r.owner,
                        PASSES[PASS_FINAL_CANVAS_FP32],
                        &[
                            (0, s_img),
                            (1, s_img),
                            (2, storage),
                            (3, storage),
                            (4, storage),
                            (5, storage),
                            (6, storage),
                            (7, storage),
                            (8, storage),
                            (9, storage),
                            (10, storage),
                            (11, st_img),
                            (12, sampler_ty),
                        ],
                        PUSH_BYTES_CANVAS,
                        (2 * FRAME_IN_SETS) as u32,
                    )?,
                    final_canvas_fp16: make_pass_set(
                        &*r.owner,
                        PASSES[PASS_FINAL_CANVAS_FP16],
                        &[
                            (0, s_img),
                            (1, s_img),
                            (2, storage),
                            (3, storage),
                            (4, storage),
                            (5, storage),
                            (6, storage),
                            (7, storage),
                            (8, storage),
                            (9, storage),
                            (10, storage),
                            (11, st_img),
                            (12, sampler_ty),
                        ],
                        PUSH_BYTES_CANVAS,
                        (2 * FRAME_IN_SETS) as u32,
                    )?,
                    final_yuv: if options.canvas_only {
                        PassSet::empty()
                    } else {
                        make_pass_set(
                            &*r.owner,
                            PASSES[PASS_FINAL_YUV],
                            &[
                                (0, s_img),
                                (1, s_img),
                                (2, s_img),
                                (3, s_img),
                                (4, s_img),
                                (5, s_img),
                                (6, storage),
                                (7, storage),
                                (8, storage),
                                (9, storage),
                                (10, storage),
                                (11, storage),
                                (12, storage),
                                (13, storage),
                                (14, storage),
                                (15, storage),
                                (16, sampler_ty),
                            ],
                            PUSH_BYTES_FINAL_YUV,
                            (2 * FRAME_IN_SETS) as u32,
                        )?
                    },
                };
                // Pre-bind static buffers for colour_general, extract_s8, final_canvas, final_yuv.
                for k in 0..2usize {
                    let info_rgb_k = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[RGB + k].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_rgb_p = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[RGB + 1 - k].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_fit = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[FIT].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_hold = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[HOLD].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_coarse = [vk::DescriptorBufferInfo::default()
                        .buffer(r.buffers[COARSE].0)
                        .range(vk::WHOLE_SIZE)];
                    let info_tmps: Vec<_> = (0..5)
                        .map(|j| {
                            [vk::DescriptorBufferInfo::default()
                                .buffer(r.blocks[j].output().0)
                                .range(vk::WHOLE_SIZE)]
                        })
                        .collect();
                    let samp_info = [vk::DescriptorImageInfo::default().sampler(ext.sampler)];
                    // extract_s8
                    d.update_descriptor_sets(
                        &[
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.extract_s8.sets[k])
                                .dst_binding(0)
                                .descriptor_type(storage)
                                .buffer_info(&info_rgb_p),
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.extract_s8.sets[k])
                                .dst_binding(1)
                                .descriptor_type(storage)
                                .buffer_info(&info_rgb_k),
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.extract_s8.sets[k])
                                .dst_binding(4)
                                .descriptor_type(storage)
                                .buffer_info(&info_tmps[0]),
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.extract_s8.sets[k])
                                .dst_binding(5)
                                .descriptor_type(storage)
                                .buffer_info(&info_tmps[1]),
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.extract_s8.sets[k])
                                .dst_binding(10)
                                .descriptor_type(storage)
                                .buffer_info(&info_coarse),
                        ],
                        &[],
                    );
                    for s_idx in 0..FRAME_IN_SETS {
                        let slot_set = k * FRAME_IN_SETS + s_idx;
                        let mut gw = vec![
                            vk::WriteDescriptorSet::default()
                                .dst_set(ext.colour_general.sets[slot_set])
                                .dst_binding(10)
                                .descriptor_type(storage)
                                .buffer_info(&info_rgb_k),
                        ];
                        let pic_info = r.tmu.as_ref().map(|t| {
                            [vk::DescriptorImageInfo::default()
                                .image_view(t.pic_imgs[k].view)
                                .image_layout(vk::ImageLayout::GENERAL)]
                        });
                        if let Some(ref pi) = pic_info {
                            gw.push(
                                vk::WriteDescriptorSet::default()
                                    .dst_set(ext.colour_general.sets[slot_set])
                                    .dst_binding(12)
                                    .descriptor_type(st_img)
                                    .image_info(pi),
                            );
                        }
                        d.update_descriptor_sets(&gw, &[]);

                        for fc in [&ext.final_canvas_fp32, &ext.final_canvas_fp16] {
                            let set = fc.sets[slot_set];
                            let mut fw = vec![
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(2)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_fit),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(3)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_hold),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(9)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_rgb_p),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(10)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_rgb_k),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(12)
                                    .descriptor_type(sampler_ty)
                                    .image_info(&samp_info),
                            ];
                            for (j, info_tmp) in info_tmps.iter().enumerate().take(5) {
                                fw.push(
                                    vk::WriteDescriptorSet::default()
                                        .dst_set(set)
                                        .dst_binding(4 + j as u32)
                                        .descriptor_type(storage)
                                        .buffer_info(info_tmp),
                                );
                            }
                            d.update_descriptor_sets(&fw, &[]);
                        }

                        if !options.canvas_only {
                            let info_out = [vk::DescriptorBufferInfo::default()
                                .buffer(r.buffers[OUT].0)
                                .range(vk::WHOLE_SIZE)];
                            let set = ext.final_yuv.sets[slot_set];
                            let mut yw = vec![
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(11)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_fit),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(12)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_hold),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(13)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_rgb_p),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(14)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_rgb_k),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(15)
                                    .descriptor_type(storage)
                                    .buffer_info(&info_out),
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(16)
                                    .descriptor_type(sampler_ty)
                                    .image_info(&samp_info),
                            ];
                            for (j, info_tmp) in info_tmps.iter().enumerate().take(5) {
                                yw.push(
                                    vk::WriteDescriptorSet::default()
                                        .dst_set(set)
                                        .dst_binding(6 + j as u32)
                                        .descriptor_type(storage)
                                        .buffer_info(info_tmp),
                                );
                            }
                            d.update_descriptor_sets(&yw, &[]);
                        }
                    }
                }
                r.ext = Some(ext);
            }
        }
        Ok(r)
    }

    /// Total bytes required by `head`, all 5 `blocks`, and RIFE's 12 own buffers (`RGB`, `FEAT`,
    /// `OUT`, `PRM`, `FIT`, `HOLD`), checked against `budget` before allocation.
    pub fn allocated_bytes(&self) -> u64 {
        self.allocated
    }

    /// Number of unique compute pipelines compiled in the shared bank across head and all 5 blocks.
    pub fn shared_plan_pipeline_count(&self) -> usize {
        self.head.compiled_pipeline_count()
    }

    /// Sets the Y'CbCr matrix and range used by the colour and final passes on subsequent pushes.
    pub fn set_color(&mut self, matrix: ColorMatrix, full_range: bool) {
        self.push[24..28].copy_from_slice(&(matrix as u32).to_le_bytes());
        self.push[28..32].copy_from_slice(&u32::from(full_range).to_le_bytes());
        if let Some(yuv) = self.yuv_in.as_mut() {
            yuv.push[24..32].copy_from_slice(&self.push[24..32]);
        }
    }

    /// Sets `ten` and the `uv` offset in `final_420`'s push constants for subsequent steps.
    pub fn set_output_ten(&mut self, ten: bool) {
        self.ten = ten;
        let (uv, _) = crate::FrameOut::layout(self.source_size, ten);
        self.push[32..36].copy_from_slice(&u32::from(ten).to_le_bytes());
        self.push[36..40].copy_from_slice(&((uv / 4) as u32).to_le_bytes());
    }

    /// Sets a continuous timestep `t` in `[1/128, 127/128]` for the blocks' steps recorded after it.
    pub fn set_timestep_f32(&mut self, t: f32) -> Result<()> {
        if !t.is_finite() || !(1.0 / 128.0..=127.0 / 128.0).contains(&t) {
            return Err(inv(format!("timestep {t} is outside [1/128, 127/128]")));
        }
        self.push[40..44].copy_from_slice(&t.to_bits().to_le_bytes());
        Ok(())
    }

    /// Sets the instant between the pair's pictures that the blocks' steps recorded after it invent: `eighths`
    /// / 8, `eighths` 1..=7 (the manifest's int8 timestep code is 128 t, exact at every eighth). Starts at 4.
    pub fn set_timestep(&mut self, eighths: u32) -> Result<()> {
        if !(1..=7).contains(&eighths) {
            return Err(inv(format!(
                "timestep {eighths}/8 is not strictly between 0 and 1"
            )));
        }
        self.set_timestep_f32(eighths as f32 / 8.0)
    }

    /// Sets per-pair camera pan (`H_cam`), shot noise floor (`sigma_bg`), and grain residual mode (`var_b`).
    pub fn set_pan_params(&mut self, params: RifePanParams) {
        self.pan = params;
        self.push[44..48].copy_from_slice(&params.sigma_bg.to_bits().to_le_bytes());
    }

    pub fn pan_params(&self) -> RifePanParams {
        self.pan
    }

    pub fn internal_size(&self) -> [u32; 2] {
        self.size
    }

    pub fn internal_scale(&self) -> u32 {
        self.internal_scale
    }

    pub fn source_size(&self) -> [u32; 2] {
        self.source_size
    }

    pub fn tmu_input(&self) -> bool {
        self.tmu.is_some()
    }

    pub fn has_pair(&self) -> bool {
        self.cache.pair_handed_out()
    }

    pub fn coarse_flow_buffer(&self) -> Option<(vk::Buffer, u64)> {
        let b = self.buffers.get(COARSE)?;
        if b.0 == vk::Buffer::null() {
            return None;
        }
        let [gw, gh] = self.coarse_flow_size();
        Some((b.0, u64::from(gw) * u64::from(gh) * 32))
    }

    pub fn coarse_flow_size(&self) -> [u32; 2] {
        let pw = self.size[0].div_ceil(64) * 64;
        let ph = self.size[1].div_ceil(64) * 64;
        let s = crate::rife_wgsl::coarse_flow_step(pw, ph);
        [(pw / 8).div_ceil(s), (ph / 8).div_ceil(s)]
    }

    pub fn coarse_flow_step(&self) -> u32 {
        let pw = self.size[0].div_ceil(64) * 64;
        let ph = self.size[1].div_ceil(64) * 64;
        crate::rife_wgsl::coarse_flow_step(pw, ph)
    }

    /// Steps from `input0` through end of `block1` (used by `record_detect`).
    pub fn detect_steps(&self) -> Range<usize> {
        let start = self.push_steps;
        let end = self
            .steps
            .iter()
            .position(|s| matches!(s, Step::Pass(3)))
            .unwrap_or(self.steps.len());
        start..end
    }

    /// Steps from `input2` through `fit`/`hold`/`close`, excluding legacy `final` (`Step::Pass(6)`).
    pub fn finish_anchor_steps(&self) -> Range<usize> {
        let start = self.detect_steps().end;
        let end = self
            .steps
            .iter()
            .position(|s| matches!(s, Step::Pass(6)))
            .unwrap_or(self.steps.len());
        start..end
    }

    /// Steps from `input0` through end of `block4`, excluding `fit`/`hold`/`close`/`final`.
    pub fn instant_flow_steps(&self) -> Range<usize> {
        let start = self.push_steps;
        let end = self
            .steps
            .iter()
            .position(|s| matches!(s, Step::Pass(7)))
            .unwrap_or(self.steps.len());
        start..end
    }

    /// Splits [`Rife::instant_flow_steps`] at `Step::Pass(5)` (`input4`) into two contiguous ranges
    /// (`input0..block3` and `input4..block4`) for `Stride-2` 2-refresh slicing.
    pub fn instant_flow_split_steps(&self) -> (Range<usize>, Range<usize>) {
        split_instant_flow_steps(&self.steps, self.push_steps)
    }

    /// The pair's steps (past a push's own colour and head steps): what [`Rife::replay`] records again.
    pub fn pair_steps(&self) -> Range<usize> {
        self.push_steps..self.steps.len()
    }

    /// Records `steps` of push `generation` again, on what its earlier ranges left (they must end at or before
    /// where the push has reached): the pair's steps run again after [`Rife::set_timestep`] invent another
    /// instant of the same pair. The cache's place is unchanged. The fit, hold and close passes do not run again:
    /// the bad-fit hold measured at the instant first recorded holds for every instant of the pair (measured off
    /// the middle, the far warp's own misfit pasted picture k over a face the network had right).
    ///
    /// # Safety
    /// As [`Rife::record`].
    pub unsafe fn replay(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
    ) -> Result<()> {
        let (len, push) = (self.steps.len(), self.push_steps);
        self.cache.admit(generation, &steps, len, push, true)?;
        let result = unsafe { self.record_steps(cb, steps, None, true) };
        if result.is_err() {
            self.cache.abandon();
        }
        result
    }

    pub fn fused_frame_in(&self) -> bool {
        self.yuv_in.is_some()
    }

    pub fn fused_frame_out(&self) -> bool {
        self.fused_frame_out
    }

    /// Binds a decoded 4:2:0 frame (`luma`, `chroma` in `layout`, with `crop` and `ten`) directly for
    /// the fused `colour_yuv` input pass (and updates `final_420` output depth via `set_output_ten`).
    /// On `internal_scale == 2` runners, routes through `colour_general` automatically.
    pub fn set_frame_in(
        &mut self,
        luma: vk::ImageView,
        chroma: vk::ImageView,
        extent: [u32; 2],
        layout: vk::ImageLayout,
        ten: bool,
        crop: [u32; 2],
    ) -> Result<()> {
        if self.internal_scale > 1 {
            let matrix = ColorMatrix::from_h273(
                match u32::from_le_bytes(self.push[24..28].try_into().unwrap()) {
                    1 => 5,
                    2 => 9,
                    3 => 7,
                    4 => 4,
                    _ => 1,
                },
            );
            let full_range = u32::from_le_bytes(self.push[28..32].try_into().unwrap()) != 0;
            return self.set_frame_in_ext(&RifeFrameIn {
                planes: [luma, chroma, chroma],
                plane_count: 2,
                extent,
                layout,
                chroma: ChromaLayout::SemiPlanar420,
                bit_depth: if ten { 10 } else { 8 },
                high_aligned: true,
                crop,
                transfer: Transfer::Sdr,
                matrix,
                full_range,
            });
        }
        crate::frame::frame_in_crop(self.source_size, extent, crop)?;
        if let Some(ext) = self.ext.as_mut() {
            ext.pending_general = None;
        }
        let yuv = self
            .yuv_in
            .as_mut()
            .ok_or_else(|| inv("Rife was not built with fused_frame_in"))?;
        let (scale, unit) = if ten {
            (65535f32, 65280f32)
        } else {
            (255f32, 255f32)
        };
        yuv.pending_views = Some([luma, chroma]);
        yuv.pending_layout = layout;
        yuv.push[32..36].copy_from_slice(&crop[0].to_le_bytes());
        yuv.push[36..40].copy_from_slice(&crop[1].to_le_bytes());
        yuv.push[40..44].copy_from_slice(&scale.to_bits().to_le_bytes());
        yuv.push[44..48].copy_from_slice(&unit.to_bits().to_le_bytes());
        self.set_output_ten(ten);
        Ok(())
    }

    /// Binds a generalized decoded frame (4:2:0, 4:2:2, 4:4:0, 4:4:4, GBR, 8/10/12-bit, SDR/PQ/HLG)
    /// for `colour_general` (also supports `internal_scale == 2`).
    pub fn set_frame_in_ext(&mut self, frame: &RifeFrameIn) -> Result<()> {
        crate::frame::frame_in_crop(self.source_size, frame.extent, frame.crop)?;
        let (scale, unit) = code_scale_unit(frame.bit_depth, frame.high_aligned)?;
        let mut frame = *frame;
        if frame.planes[0] == vk::ImageView::null() || frame.planes[1] == vk::ImageView::null() {
            return Err(inv("set_frame_in_ext: null required plane view"));
        }
        if frame.plane_count <= 2 && frame.planes[2] == vk::ImageView::null() {
            frame.planes[2] = frame.planes[1];
        } else if frame.plane_count >= 3 && frame.planes[2] == vk::ImageView::null() {
            return Err(inv("set_frame_in_ext: null plane 2 view for 3-plane frame"));
        }
        let ext = self
            .ext
            .as_mut()
            .ok_or_else(|| inv("Rife was not built with extended/TMU/canvas support"))?;
        let [w, h] = self.size;
        let pw = w.div_ceil(64) * 64;
        let ph = h.div_ceil(64) * 64;
        let layout_flags = (frame.chroma as u32 & 7)
            | ((frame.transfer as u32 & 3) << 4)
            | ((self.internal_scale & 3) << 7);
        let words = [
            w,
            h,
            pw,
            ph,
            0,
            u32::from_le_bytes(self.push[20..24].try_into().unwrap()),
            frame.matrix as u32,
            u32::from(frame.full_range),
            frame.crop[0],
            frame.crop[1],
            scale.to_bits(),
            unit.to_bits(),
            layout_flags,
            self.source_size[0],
            self.source_size[1],
            0,
        ];
        let mut push = [0u8; PUSH_BYTES_GENERAL];
        for (i, word) in words.iter().enumerate() {
            push[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        ext.pending_general = Some((frame, push));
        self.set_color(frame.matrix, frame.full_range);
        self.set_output_ten(frame.bit_depth >= 10);
        Ok(())
    }

    /// Splits slow convolution steps into row bands according to `counts` (one entry per current step),
    /// rebuilding the combined step list cleanly.
    pub fn split_bands(&mut self, counts: &[u32]) -> Result<()> {
        if counts.len() != self.steps.len() {
            return Err(inv("one band count per RIFE step"));
        }
        let mut head_counts = vec![1u32; self.head.steps()];
        let mut block_counts: [Vec<u32>; 5] =
            std::array::from_fn(|i| vec![1u32; self.blocks[i].steps()]);
        for (&step, &c) in self.steps.iter().zip(counts) {
            match step {
                Step::Pass(_) => {}
                Step::Head(k) => head_counts[k] = c,
                Step::Block(i, k) => block_counts[i][k] = c,
            }
        }
        if head_counts.iter().any(|&c| c > 1) {
            self.head.split_bands(&head_counts)?;
        }
        for (block, counts) in self.blocks.iter_mut().zip(&block_counts) {
            if counts.iter().any(|&c| c > 1) {
                block.split_bands(counts)?;
            }
        }
        let block_steps: [usize; 5] = self
            .blocks
            .iter()
            .map(Plan::steps)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let (steps, push_steps) = step_list_full(
            self.head_start,
            self.head.steps(),
            block_steps,
            self.hold(),
            !self.canvas_only,
        );
        self.steps = steps;
        self.push_steps = push_steps;
        Ok(())
    }

    /// The caller's source buffer holds a new restored picture (when the first returned step runs). Returns
    /// the push's generation and the steps to record with it, in any number of consecutive ranges: the colour
    /// pass, the head and the copy of its features alone after a `cut`, after [`Rife::reset`], on the first
    /// picture or when the previous push's features copy was not confirmed ([`Rife::confirm`]); with them the
    /// pair (previous, new) otherwise, whose last step writes [`Rife::output`].
    pub fn push(&mut self, cut: bool) -> (u64, Range<usize>) {
        let steps = if self.cache.push(cut) {
            0..self.steps.len()
        } else {
            0..self.push_steps
        };
        (self.cache.generation, steps)
    }

    /// Binds a new source buffer (the restoration plan was rebuilt), `bytes` exactly width x height x 16.
    ///
    /// # Safety
    /// No submitted command buffer that records the colour pass may still be pending.
    pub unsafe fn set_source(&mut self, buffer: vk::Buffer, bytes: u64) -> Result<()> {
        if self.yuv_in.is_some() {
            return Err(inv(
                "Rife with fused_frame_in has no external source buffer",
            ));
        }
        let [w, h] = self.size;
        if bytes != u64::from(w) * u64::from(h) * 16 {
            return Err(inv("source buffer is not the picture's size"));
        }
        let info = [vk::DescriptorBufferInfo::default()
            .buffer(buffer)
            .range(vk::WHOLE_SIZE)];
        let writes: Vec<_> = self.sets[0]
            .iter()
            .map(|&set| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(11)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&info)
            })
            .collect();
        unsafe { self.owner.device().update_descriptor_sets(&writes, &[]) };
        Ok(())
    }

    /// Forgets the previous picture (a seek): the next push runs no pair, and earlier ranges are refused.
    pub fn reset(&mut self) {
        self.cache.reset();
        if let Some(ext) = self.ext.as_mut() {
            ext.pending_general = None;
        }
    }

    /// The command buffer carrying every range of push `generation` recorded so far was submitted: its picture
    /// is stored and the next push may pair with it. Call it after each successful submit.
    pub fn confirm(&mut self, generation: u64) {
        self.cache.confirm(generation);
    }

    /// A recorded range of the last push will never run (its submit failed, or its command buffer was dropped
    /// or reset unsubmitted): an unconfirmed picture is forgotten, the next push pairs nothing with it, and no
    /// later range of that push is recorded.
    pub fn abandon(&mut self) {
        self.cache.abandon();
    }

    pub fn counters(&self) -> Counters {
        self.cache.counters
    }

    pub fn steps(&self) -> usize {
        self.steps.len()
    }

    /// Whether this runner runs the hold pass ([`rife_hold`] when it was made).
    pub fn hold(&self) -> bool {
        self.steps.contains(&Step::Pass(8))
    }

    /// A name per step: colour, head.N, inputI, blockI.N, fit, hold, close, final.
    pub fn step_names(&self) -> Vec<String> {
        self.steps
            .iter()
            .map(|s| match *s {
                Step::Pass(0) => "colour".into(),
                Step::Pass(6) => "final".into(),
                Step::Pass(7) => "fit".into(),
                Step::Pass(8) => "hold".into(),
                Step::Pass(9) => "close".into(),
                Step::Pass(p) => format!("input{}", p - 1),
                Step::Head(k) => format!("head.{k}"),
                Step::Block(i, k) => format!("block{i}.{k}"),
            })
            .collect()
    }

    /// The invented picture of the last pair (written only by the last step): either packed 4:2:0
    /// bytes when [`Rife::fused_frame_out`] is true (`FrameOut::layout(size, ten).1`), or Y'CbCr
    /// coded / 255 float quads (`w x h x 16` bytes) when unfused.
    pub fn output(&self) -> (vk::Buffer, u64) {
        let b = self.buffers[OUT];
        let bytes = if self.canvas_only {
            0
        } else if self.fused_frame_out {
            crate::FrameOut::layout(self.source_size, self.ten).1
        } else {
            u64::from(self.size[0]) * u64::from(self.size[1]) * 16
        };
        (b.0, bytes)
    }

    /// Channels, height, width of the output (source size).
    pub fn output_size(&self) -> [u32; 3] {
        [3, self.source_size[1], self.source_size[0]]
    }

    /// For tools and tests, the buffer behind a stored vector's name: rgb0/rgb1 and head0/head1 (the previous
    /// and the newest picture), blockI_codes (block I's input, clobbered when the block runs), blockI_k2 (its
    /// output), fit, hold, final_ycc. In the activation layout (codes packed four per word).
    pub fn buffer(&self, name: &str) -> Option<(vk::Buffer, u64)> {
        let k = self.cache.newest;
        let own = |i: usize, len: u64| {
            (self.buffers[i].0 != vk::Buffer::null()).then_some((self.buffers[i].0, len))
        };
        let block = |s: &str| {
            s.parse::<usize>()
                .ok()
                .filter(|&i| i < 5)
                .map(|i| &self.blocks[i])
        };
        let rgb = self.head.input().1;
        let feat = self.feat_bytes;
        match name {
            "rgb0" => own(RGB + 1 - k, rgb),
            "rgb1" => own(RGB + k, rgb),
            "head0" => own(FEAT + 1 - k, feat),
            "head1" => own(FEAT + k, feat),
            "final_ycc" => Some(self.output()),
            "fit" => own(FIT, rgb / 16),
            "hold" => own(HOLD, rgb / 1024),
            _ => {
                let rest = name.strip_prefix("block")?;
                if let Some(i) = rest.strip_suffix("_codes") {
                    Some(block(i)?.input())
                } else {
                    Some(block(rest.strip_suffix("_k2")?)?.output())
                }
            }
        }
    }

    /// Records `steps` (with a barrier before each pass and one after the last step) into `cb`, for the
    /// pictures of the last push, whose `generation` it must be. Refused with an error, nothing recorded: a
    /// range of an older, abandoned or reset push, the pair's steps when the push handed out no pair, and a
    /// range that does not start where the previous one of the push ended. The picture counts as stored only
    /// after [`Rife::confirm`]. With `queries`, one timestamp before the first step and one after each,
    /// from the given index (the caller resets the pool); timed plan steps are recorded one by one, so each
    /// carries its own barriers. No submit, wait, readback or allocation.
    ///
    /// # Safety
    /// As [`Plan::record`]; the caller's source buffer (or bound Y/UV image views when `fused_frame_in`)
    /// holds the pushed picture when the colour step runs.
    pub unsafe fn record(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
        queries: Option<(vk::QueryPool, u32)>,
    ) -> Result<()> {
        let (len, push) = (self.steps.len(), self.push_steps);
        self.cache.admit(generation, &steps, len, push, false)?;
        let end = steps.end;
        match unsafe { self.record_steps(cb, steps, queries, false) } {
            Ok(()) => {
                self.cache.advance(end);
                Ok(())
            }
            Err(e) => {
                // Part of the range is in `cb`, which the caller drops.
                self.cache.abandon();
                Err(e)
            }
        }
    }

    /// Records `detect` phase (`colour`+`head` if not yet run, then `input0..block1`, then
    /// `extract_s8_flow` into [`Rife::coarse_flow_buffer`]).
    /// # Safety
    /// As [`Rife::record`].
    pub unsafe fn record_detect(&mut self, generation: u64, cb: vk::CommandBuffer) -> Result<()> {
        self.set_timestep_f32(0.5)?;
        let det = self.detect_steps();
        let start = if self.cache.starts_at(0) {
            0
        } else {
            det.start
        };
        let steps = start..det.end;
        unsafe { self.record(generation, cb, steps, None)? };
        if let Some(ext) = self.ext.as_ref() {
            let d = self.owner.device();
            let k = self.cache.newest;
            let [gw, gh] = self.coarse_flow_size();
            unsafe {
                barrier_compute(d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, ext.extract_s8.pipeline);
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    ext.extract_s8.layout,
                    0,
                    &[ext.extract_s8.sets[k]],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    ext.extract_s8.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &self.push,
                );
                d.cmd_dispatch(cb, gw.div_ceil(8), gh.div_ceil(8), 1);
                barrier(d, cb);
            }
        }
        Ok(())
    }

    /// Records `finish_anchor` phase (`input2..block4` + `fit` + `hold`/`close` if enabled), skipping legacy `final`.
    /// # Safety
    /// As [`Rife::record`].
    pub unsafe fn record_finish_anchor(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
    ) -> Result<()> {
        let steps = self.finish_anchor_steps();
        unsafe { self.record(generation, cb, steps, None) }
    }

    /// Replays `input0..block4` at continuous timestep `t` without touching `fit`/`hold`/`close`.
    /// # Safety
    /// As [`Rife::replay`].
    pub unsafe fn record_instant(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        t: f32,
    ) -> Result<()> {
        let steps = self.instant_flow_steps();
        unsafe { self.record_instant_range(generation, cb, t, steps) }
    }

    /// Replays a subrange of [`Rife::instant_flow_steps`] (such as a half from
    /// [`Rife::instant_flow_split_steps`]) at continuous timestep `t` without touching `fit`/`hold`/`close`.
    /// # Safety
    /// As [`Rife::replay`].
    pub unsafe fn record_instant_range(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        t: f32,
        steps: Range<usize>,
    ) -> Result<()> {
        self.set_timestep_f32(t)?;
        unsafe { self.replay(generation, cb, steps) }
    }

    /// Records the legacy `final` pass (`pass6..pass6+1`), using `record` when the cache cursor
    /// has not yet passed it and `replay` on subsequent instants of the same pair (needed when
    /// source width is not a multiple of 4 and `record_final_yuv` is unavailable).
    /// # Safety
    /// As [`Rife::record`] / [`Rife::replay`].
    pub unsafe fn record_final_legacy(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
    ) -> Result<()> {
        let pass6 = self.steps().saturating_sub(1);
        if self.cache.next.is_some_and(|next| next <= pass6) {
            unsafe { self.record(generation, cb, pass6..pass6 + 1, None) }
        } else {
            unsafe { self.replay(generation, cb, pass6..pass6 + 1) }
        }
    }

    /// Synthesizes post-restoration linear `SavedCanvas` RGB into `target.target` using RIFE's 5-block
    /// pyramid, Catmull-Rom 5-tap, pan-aware `bad_fit` (`H_cam`), perceptual guards, and `var_b` grain.
    /// # Safety
    /// All image views stay valid in their declared layouts until `cb` completes; flow buffers hold the
    /// pair's outputs for the current instant `t`.
    pub unsafe fn record_final_canvas(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        target: &RifeCanvasTarget,
    ) -> Result<()> {
        if generation != self.cache.generation || !self.cache.admitted() {
            return Err(inv("record_final_canvas: invalid push generation"));
        }
        if target.canvas.contains(&0) || target.output.contains(&0) {
            return Err(inv("record_final_canvas: zero canvas or output extent"));
        }
        let ext = self
            .ext
            .as_mut()
            .ok_or_else(|| inv("Rife was not built with canvas/ext support"))?;
        let d = self.owner.device();
        let k = self.cache.newest;
        let fc = if target.fp16 {
            &mut ext.final_canvas_fp16
        } else {
            &mut ext.final_canvas_fp32
        };
        let slot_idx = k * FRAME_IN_SETS + fc.next;
        fc.next = (fc.next + 1) % FRAME_IN_SETS;
        let set = fc.sets[slot_idx];
        let info0 = [vk::DescriptorImageInfo::default()
            .image_view(target.canvas0)
            .image_layout(target.layout0)];
        let info1 = [vk::DescriptorImageInfo::default()
            .image_view(target.canvas1)
            .image_layout(target.layout1)];
        let info_dst = [vk::DescriptorImageInfo::default()
            .image_view(target.target)
            .image_layout(target.target_layout)];
        let [iw, ih] = self.size;
        let (pw, ph) = (iw.div_ceil(64) * 64, ih.div_ceil(64) * 64);
        let base_hold = u32::from_le_bytes(self.push[20..24].try_into().unwrap());
        let flags =
            base_hold | (u32::from(self.pan.var_b_grain) << 2) | (u32::from(target.has_b) << 3);
        let t_bits = u32::from_le_bytes(self.push[40..44].try_into().unwrap());
        let peak_nits = if target.peak_nits > 0.0 {
            target.peak_nits
        } else {
            1.0
        };
        let words = [
            iw,
            ih,
            pw,
            ph,
            target.canvas[0],
            target.canvas[1],
            target.origin[0],
            target.origin[1],
            target.output[0],
            target.output[1],
            flags,
            t_bits,
            self.pan.sigma_bg.to_bits(),
            target.black_nits.to_bits(),
            self.pan.h_cam[0].to_bits(),
            self.pan.h_cam[1].to_bits(),
            self.pan.h_cam[2].to_bits(),
            self.pan.h_cam[3].to_bits(),
            self.pan.h_cam[4].to_bits(),
            self.pan.h_cam[5].to_bits(),
            peak_nits.to_bits(),
        ];
        let mut push = [0u8; PUSH_BYTES_CANVAS];
        for (i, w) in words.iter().enumerate() {
            push[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        unsafe {
            d.update_descriptor_sets(
                &[
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&info0),
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&info1),
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(11)
                        .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                        .image_info(&info_dst),
                ],
                &[],
            );
            barrier_compute(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, fc.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                fc.layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(cb, fc.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            d.cmd_dispatch(
                cb,
                target.canvas[0].div_ceil(8),
                target.canvas[1].div_ceil(8),
                1,
            );
            barrier(d, cb);
        }
        if target.has_b {
            self.cache.recorded(Step::Pass(6), usize::MAX, true);
        }
        Ok(())
    }

    /// Synthesizes directly from decoded Y/UV (or Y/U/V) frames into `buffers[OUT]` in
    /// `FrameOut::layout(source_size, target.dst_ten)` with zero RGB round-trip.
    /// # Safety
    /// All image views stay valid in their declared layouts until `cb` completes.
    pub unsafe fn record_final_yuv(
        &mut self,
        generation: u64,
        cb: vk::CommandBuffer,
        target: &RifeYuvTarget,
    ) -> Result<()> {
        if generation != self.cache.generation || !self.cache.admitted() {
            return Err(inv("record_final_yuv: invalid push generation"));
        }
        if self.canvas_only {
            return Err(inv("record_final_yuv unavailable when canvas_only=true"));
        }
        let [sw, sh] = self.source_size;
        if !sw.is_multiple_of(4) {
            return Err(inv("record_final_yuv requires source width multiple of 4"));
        }
        crate::frame::frame_in_crop(self.source_size, target.extent, target.crop)?;
        let semiplanar = matches!(
            target.chroma,
            ChromaLayout::SemiPlanar420 | ChromaLayout::SemiPlanar422 | ChromaLayout::SemiPlanar444
        );
        let (scale, unit) = code_scale_unit(target.src_bit_depth, target.src_high_aligned)?;
        let (uv_bytes, _) = crate::FrameOut::layout(self.source_size, target.dst_ten);
        self.ten = target.dst_ten;
        let ext = self
            .ext
            .as_mut()
            .ok_or_else(|| inv("Rife was not built with ext/YUV support"))?;
        let d = self.owner.device();
        let k = self.cache.newest;
        let fy = &mut ext.final_yuv;
        let slot_idx = k * FRAME_IN_SETS + fy.next;
        fy.next = (fy.next + 1) % FRAME_IN_SETS;
        let set = fy.sets[slot_idx];
        let mut v0 = [target.planes0[0], target.planes0[1], target.planes0[2]];
        let mut v1 = [target.planes1[0], target.planes1[1], target.planes1[2]];
        if v0[0] == vk::ImageView::null()
            || v0[1] == vk::ImageView::null()
            || v1[0] == vk::ImageView::null()
            || v1[1] == vk::ImageView::null()
        {
            return Err(inv("record_final_yuv: null required plane view"));
        }
        if target.plane_count <= 2 {
            if v0[2] == vk::ImageView::null() {
                v0[2] = v0[1];
            }
            if v1[2] == vk::ImageView::null() {
                v1[2] = v1[1];
            }
        } else if v0[2] == vk::ImageView::null() || v1[2] == vk::ImageView::null() {
            return Err(inv("record_final_yuv: null plane 2 view for 3-plane frame"));
        }
        let infos0: Vec<_> = v0
            .iter()
            .map(|&v| {
                [vk::DescriptorImageInfo::default()
                    .image_view(v)
                    .image_layout(target.layout0)]
            })
            .collect();
        let infos1: Vec<_> = v1
            .iter()
            .map(|&v| {
                [vk::DescriptorImageInfo::default()
                    .image_view(v)
                    .image_layout(target.layout1)]
            })
            .collect();
        let mut writes = Vec::with_capacity(6);
        for i in 0..3usize {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(i as u32)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&infos0[i]),
            );
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(3 + i as u32)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&infos1[i]),
            );
        }
        let [iw, ih] = self.size;
        let (pw, ph) = (iw.div_ceil(64) * 64, ih.div_ceil(64) * 64);
        let is_planar_3 = matches!(
            target.chroma,
            ChromaLayout::Planar420
                | ChromaLayout::Planar422
                | ChromaLayout::Planar440
                | ChromaLayout::Planar444
                | ChromaLayout::Gbr
        );
        if is_planar_3 && target.plane_count != 3 {
            return Err(inv(
                "record_final_yuv: planar 3-plane format requires plane_count == 3",
            ));
        }
        let full_cx = matches!(
            target.chroma,
            ChromaLayout::Planar444
                | ChromaLayout::SemiPlanar444
                | ChromaLayout::Planar440
                | ChromaLayout::Gbr
        );
        let full_cy = matches!(
            target.chroma,
            ChromaLayout::Planar422
                | ChromaLayout::SemiPlanar422
                | ChromaLayout::Planar444
                | ChromaLayout::SemiPlanar444
                | ChromaLayout::Gbr
        );
        let is_gbr = matches!(target.chroma, ChromaLayout::Gbr);
        let base_hold = u32::from_le_bytes(self.push[20..24].try_into().unwrap());
        let flags = base_hold
            | (u32::from(self.pan.var_b_grain) << 2)
            | (u32::from(target.has_b) << 3)
            | (u32::from(semiplanar) << 4)
            | (u32::from(target.dst_ten) << 5)
            | (u32::from(full_cx) << 6)
            | (u32::from(full_cy) << 7)
            | (u32::from(is_gbr) << 8);
        let t_bits = u32::from_le_bytes(self.push[40..44].try_into().unwrap());
        let words = [
            iw,
            ih,
            pw,
            ph,
            sw,
            sh,
            target.crop[0],
            target.crop[1],
            (uv_bytes / 4) as u32,
            flags,
            scale.to_bits(),
            unit.to_bits(),
            t_bits,
            self.pan.sigma_bg.to_bits(),
            self.pan.h_cam[0].to_bits(),
            self.pan.h_cam[1].to_bits(),
            self.pan.h_cam[2].to_bits(),
            self.pan.h_cam[3].to_bits(),
            self.pan.h_cam[4].to_bits(),
            self.pan.h_cam[5].to_bits(),
        ];
        let mut push = [0u8; PUSH_BYTES_FINAL_YUV];
        for (i, w) in words.iter().enumerate() {
            push[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        unsafe {
            d.update_descriptor_sets(&writes, &[]);
            barrier_compute(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, fy.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                fy.layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(cb, fy.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            d.cmd_dispatch(cb, sw.div_ceil(16), sh.div_ceil(8), 1);
            barrier(d, cb);
        }
        if target.has_b {
            self.cache.recorded(Step::Pass(6), usize::MAX, true);
        }
        Ok(())
    }

    /// [`Rife::record`]'s commands, for a range already admitted; a `replay` leaves out the fit, hold and close
    /// passes.
    unsafe fn record_steps(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
        queries: Option<(vk::QueryPool, u32)>,
        replay: bool,
    ) -> Result<()> {
        let owner = self.owner.clone();
        let d = owner.device();
        let k = self.cache.newest;
        let head_last = self.head.steps().saturating_sub(1);
        let has_tmu = self.tmu.is_some();
        unsafe {
            if let Some((pool, first)) = queries {
                d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, pool, first);
            }
            if steps.start < steps.end {
                barrier(d, cb);
            }
            let mut at = steps.start;
            while at < steps.end {
                if at > steps.start {
                    barrier_compute(d, cb);
                }
                let mut end = at + 1;
                match self.steps[at] {
                    Step::Pass(7..=9) if replay => {}
                    Step::Pass(0)
                        if self
                            .ext
                            .as_ref()
                            .is_some_and(|e| e.pending_general.is_some()) =>
                    {
                        if let Some(tmu) = self.tmu.as_ref() {
                            img_barrier(
                                d,
                                cb,
                                tmu.pic_imgs[k].image,
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::GENERAL,
                                vk::AccessFlags::empty(),
                                vk::AccessFlags::SHADER_WRITE,
                            );
                        }
                        let ext = self.ext.as_mut().unwrap();
                        let (frame, g_push) = ext.pending_general.unwrap();
                        let slot_idx = k * FRAME_IN_SETS + ext.colour_general.next;
                        ext.colour_general.next = (ext.colour_general.next + 1) % FRAME_IN_SETS;
                        let set = ext.colour_general.sets[slot_idx];
                        let infos: Vec<_> = frame
                            .planes
                            .iter()
                            .map(|&v| {
                                [vk::DescriptorImageInfo::default()
                                    .image_view(v)
                                    .image_layout(frame.layout)]
                            })
                            .collect();
                        let writes: Vec<_> = (0..3usize)
                            .map(|i| {
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(i as u32)
                                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                                    .image_info(&infos[i])
                            })
                            .collect();
                        d.update_descriptor_sets(&writes, &[]);
                        d.cmd_bind_pipeline(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            ext.colour_general.pipeline,
                        );
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            ext.colour_general.layout,
                            0,
                            &[set],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            ext.colour_general.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &g_push,
                        );
                        let [pw, ph] = [
                            self.size[0].div_ceil(64) * 64,
                            self.size[1].div_ceil(64) * 64,
                        ];
                        d.cmd_dispatch(cb, pw.div_ceil(8), ph.div_ceil(8), 1);
                        if let Some(tmu) = self.tmu.as_ref() {
                            img_barrier(
                                d,
                                cb,
                                tmu.pic_imgs[k].image,
                                vk::ImageLayout::GENERAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                vk::AccessFlags::SHADER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                            );
                        }
                        if self.head_start == 1 {
                            barrier_compute(d, cb);
                            self.head.set_slot(k);
                            self.head.record_inner(cb, 0..1, None, false, false)?;
                        }
                    }
                    Step::Pass(0) if self.yuv_in.is_some() => {
                        if let Some(tmu) = self.tmu.as_ref() {
                            img_barrier(
                                d,
                                cb,
                                tmu.pic_imgs[k].image,
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::GENERAL,
                                vk::AccessFlags::empty(),
                                vk::AccessFlags::SHADER_WRITE,
                            );
                        }
                        let yuv = self.yuv_in.as_mut().unwrap();
                        let [luma, chroma] = yuv.pending_views.ok_or_else(|| {
                            inv("Rife: set_frame_in must be called before recording colour_yuv")
                        })?;
                        let set = yuv.sets[k][yuv.next[k]];
                        yuv.next[k] = (yuv.next[k] + 1) % FRAME_IN_SETS;
                        let infos = [luma, chroma].map(|v| {
                            [vk::DescriptorImageInfo::default()
                                .image_view(v)
                                .image_layout(yuv.pending_layout)]
                        });
                        let writes: Vec<_> = infos
                            .iter()
                            .enumerate()
                            .map(|(i, info)| {
                                vk::WriteDescriptorSet::default()
                                    .dst_set(set)
                                    .dst_binding(i as u32)
                                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                                    .image_info(info)
                            })
                            .collect();
                        d.update_descriptor_sets(&writes, &[]);
                        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, yuv.pipeline);
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            yuv.layout,
                            0,
                            &[set],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            yuv.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &yuv.push[..yuv.push_len],
                        );
                        let [x, y, z] = yuv.groups;
                        d.cmd_dispatch(cb, x, y, z);
                        if let Some(tmu) = self.tmu.as_ref() {
                            img_barrier(
                                d,
                                cb,
                                tmu.pic_imgs[k].image,
                                vk::ImageLayout::GENERAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                vk::AccessFlags::SHADER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                            );
                        }
                    }
                    Step::Pass(0) if has_tmu => {
                        let tmu = self.tmu.as_ref().unwrap();
                        img_barrier(
                            d,
                            cb,
                            tmu.pic_imgs[k].image,
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::GENERAL,
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::SHADER_WRITE,
                        );
                        d.cmd_bind_pipeline(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            tmu.colour_tmu.pipeline,
                        );
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            tmu.colour_tmu.layout,
                            0,
                            &[tmu.colour_tmu.sets[k]],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            tmu.colour_tmu.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &self.push,
                        );
                        let [x, y, z] = self.groups[0];
                        d.cmd_dispatch(cb, x, y, z);
                        img_barrier(
                            d,
                            cb,
                            tmu.pic_imgs[k].image,
                            vk::ImageLayout::GENERAL,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            vk::AccessFlags::SHADER_WRITE,
                            vk::AccessFlags::SHADER_READ,
                        );
                    }
                    Step::Pass(p @ 1..=5) if has_tmu => {
                        let tmu = self.tmu.as_ref().unwrap();
                        let i = p - 1;
                        d.cmd_bind_pipeline(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            tmu.input_pipelines[i],
                        );
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            tmu.input_layout,
                            0,
                            &[tmu.input_sets[i][k]],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            tmu.input_layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &self.push,
                        );
                        let [x, y, z] = self.groups[p];
                        d.cmd_dispatch(cb, x, y, z);
                    }
                    Step::Pass(p) => {
                        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipelines[p]);
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.layout,
                            0,
                            &[self.sets[p][k]],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            self.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &self.push,
                        );
                        let [x, y, z] = self.groups[p];
                        d.cmd_dispatch(cb, x, y, z);
                    }
                    first @ (Step::Head(s) | Step::Block(_, s)) => {
                        // Untimed, consecutive steps of one plan go in one call, with the plan's own compute barriers.
                        while queries.is_none()
                            && end < steps.end
                            && match (first, self.steps[end]) {
                                (Step::Head(_), Step::Head(_)) => true,
                                (Step::Block(i, _), Step::Block(j, _)) => i == j,
                                _ => false,
                            }
                        {
                            end += 1;
                        }
                        let plan = match first {
                            Step::Block(i, _) => &mut self.blocks[i],
                            _ => {
                                self.head.set_slot(k);
                                &mut self.head
                            }
                        };
                        plan.record_inner(cb, s..s + (end - at), None, false, false)?;
                        if matches!(first, Step::Head(_))
                            && has_tmu
                            && (s..s + (end - at)).contains(&head_last)
                        {
                            let tmu = self.tmu.as_ref().unwrap();
                            img_barrier(
                                d,
                                cb,
                                tmu.feat_imgs[k].image,
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::GENERAL,
                                vk::AccessFlags::empty(),
                                vk::AccessFlags::SHADER_WRITE,
                            );
                            barrier_compute(d, cb);
                            d.cmd_bind_pipeline(
                                cb,
                                vk::PipelineBindPoint::COMPUTE,
                                tmu.feat_to_tex.pipeline,
                            );
                            d.cmd_bind_descriptor_sets(
                                cb,
                                vk::PipelineBindPoint::COMPUTE,
                                tmu.feat_to_tex.layout,
                                0,
                                &[tmu.feat_to_tex.sets[k]],
                                &[],
                            );
                            d.cmd_push_constants(
                                cb,
                                tmu.feat_to_tex.layout,
                                vk::ShaderStageFlags::COMPUTE,
                                0,
                                &self.push,
                            );
                            let [x, y, z] = self.groups[0];
                            d.cmd_dispatch(cb, x, y, z);
                            img_barrier(
                                d,
                                cb,
                                tmu.feat_imgs[k].image,
                                vk::ImageLayout::GENERAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                vk::AccessFlags::SHADER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                            );
                        }
                    }
                }
                if let Some((pool, first)) = queries {
                    let n = (end - steps.start) as u32;
                    d.cmd_write_timestamp(
                        cb,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        pool,
                        first + n,
                    );
                }
                for i in at..end {
                    self.cache
                        .recorded(self.steps[i], head_last, i + 1 == self.steps.len());
                }
                at = end;
            }
            if steps.start < steps.end {
                barrier(d, cb);
            }
        }
        Ok(())
    }

    /// The median cost of each step in milliseconds, as [`Plan::measure_steps`]: every step of a full pair, on
    /// written slots. When the last push handed out no pair, its own steps run first (submitted and waited
    /// for) and the same picture is pushed again, so the pair reads two stored pictures; each call then
    /// records the whole pair again. It marks what [`Rife::record`] marks.
    pub fn measure_steps(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
    ) -> Result<Vec<f64>> {
        let mut _temp_planes = None;
        if self
            .yuv_in
            .as_ref()
            .is_some_and(|yuv| yuv.pending_views.is_none())
        {
            let guard = TempYuvPlanes::new(&self.owner, queue, queue_family, self.source_size)?;
            self.set_frame_in(
                guard.views[0],
                guard.views[1],
                self.source_size,
                vk::ImageLayout::GENERAL,
                false,
                [0, 0],
            )?;
            _temp_planes = Some(guard);
        }
        if !self.cache.pair_handed_out() {
            let g = self.cache.generation;
            self.run(queue, queue_family, g, 0..self.push_steps)?;
            self.push(false);
        }
        if !self.cache.admitted() {
            if _temp_planes.is_some()
                && let Some(yuv) = self.yuv_in.as_mut()
            {
                yuv.pending_views = None;
            }
            return Err(inv("the steps of an abandoned or reset push"));
        }
        // The measurement records the whole pair again on each call.
        self.cache.advance(0);
        let (n, owner, g) = (self.steps(), self.owner.clone(), self.cache.generation);
        let result = measure(
            &*owner,
            n,
            queue,
            queue_family,
            valid_bits,
            warmup,
            runs,
            n,
            || false,
            &mut |cb, q, steps| unsafe { self.record(g, cb, steps, Some((q, 0))) },
        );
        if _temp_planes.is_some()
            && let Some(yuv) = self.yuv_in.as_mut()
        {
            yuv.pending_views = None;
        }
        match &result {
            Ok(_) => self.cache.confirm(g),
            Err(_) => self.cache.abandon(),
        }
        result
    }

    /// Records `steps`, submits, waits and confirms (abandons on an error). For tests and tools; the player
    /// records into its own command buffer. A range that does not start where the push's previous one ended
    /// is a replay ([`Rife::replay`]), run again on what the earlier runs left: it must end at or before that point.
    pub fn run(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        generation: u64,
        steps: Range<usize>,
    ) -> Result<()> {
        let owner = self.owner.clone();
        let (len, push) = (self.steps.len(), self.push_steps);
        let replay = !self.cache.starts_at(steps.start);
        let result = one_shot(&*owner, queue, queue_family, &mut |cb| unsafe {
            if replay {
                self.cache.admit(generation, &steps, len, push, true)?;
                self.record_steps(cb, steps.clone(), None, true)
            } else {
                self.record(generation, cb, steps.clone(), None)
            }
        });
        match &result {
            Ok(()) => self.cache.confirm(generation),
            Err(_) => self.cache.abandon(),
        }
        result
    }
}

pub(crate) struct TempYuvPlanes {
    owner: Arc<dyn DeviceOwner>,
    images: [vk::Image; 2],
    memories: [vk::DeviceMemory; 2],
    pub(crate) views: [vk::ImageView; 2],
}

impl TempYuvPlanes {
    pub(crate) fn new(
        owner: &Arc<dyn DeviceOwner>,
        queue: vk::Queue,
        queue_family: u32,
        [w, h]: [u32; 2],
    ) -> Result<Self> {
        let d = owner.device();
        let mut out = Self {
            owner: owner.clone(),
            images: [vk::Image::null(); 2],
            memories: [vk::DeviceMemory::null(); 2],
            views: [vk::ImageView::null(); 2],
        };
        let specs = [
            (vk::Format::R8_UNORM, w, h),
            (vk::Format::R8G8_UNORM, w.div_ceil(2), h.div_ceil(2)),
        ];
        unsafe {
            for (i, &(format, iw, ih)) in specs.iter().enumerate() {
                let image = d.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width: iw,
                            height: ih,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST),
                    None,
                )?;
                out.images[i] = image;
                let req = d.get_image_memory_requirements(image);
                let mem_props = owner.memory();
                let local = [
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    vk::MemoryPropertyFlags::empty(),
                ];
                let ty = crate::exec::memory_type(&mem_props, req.memory_type_bits, &local)
                    .ok_or_else(|| inv("no suitable memory type for temporary YUV plane"))?;
                let mem = d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ty),
                    None,
                )?;
                out.memories[i] = mem;
                d.bind_image_memory(image, mem, 0)?;
                out.views[i] = d.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            level_count: 1,
                            layer_count: 1,
                            ..Default::default()
                        }),
                    None,
                )?;
            }
            one_shot(&**owner, queue, queue_family, &mut |cb| {
                let sub = vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    level_count: 1,
                    layer_count: 1,
                    ..Default::default()
                };
                let barriers: Vec<_> = out
                    .images
                    .iter()
                    .map(|&image| {
                        vk::ImageMemoryBarrier::default()
                            .old_layout(vk::ImageLayout::UNDEFINED)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::empty())
                            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .image(image)
                            .subresource_range(sub)
                    })
                    .collect();
                d.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
                for &image in &out.images {
                    d.cmd_clear_color_image(
                        cb,
                        image,
                        vk::ImageLayout::GENERAL,
                        &vk::ClearColorValue {
                            float32: [0.0, 0.0, 0.0, 0.0],
                        },
                        &[sub],
                    );
                }
                let post: Vec<_> = out
                    .images
                    .iter()
                    .map(|&image| {
                        vk::ImageMemoryBarrier::default()
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .dst_access_mask(vk::AccessFlags::SHADER_READ)
                            .image(image)
                            .subresource_range(sub)
                    })
                    .collect();
                d.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &post,
                );
                Ok(())
            })?;
        }
        Ok(out)
    }
}

impl Drop for TempYuvPlanes {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &v in &self.views {
                if v != vk::ImageView::null() {
                    d.destroy_image_view(v, None);
                }
            }
            for &im in &self.images {
                if im != vk::Image::null() {
                    d.destroy_image(im, None);
                }
            }
            for &m in &self.memories {
                if m != vk::DeviceMemory::null() {
                    d.free_memory(m, None);
                }
            }
        }
    }
}

impl Drop for Rife {
    fn drop(&mut self) {
        self.tmu = None;
        self.ext = None;
        self.yuv_in = None;
        let d = self.owner.device();
        unsafe {
            for &(buffer, memory) in &self.buffers {
                if buffer != vk::Buffer::null() {
                    d.destroy_buffer(buffer, None);
                }
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
            for &p in &self.pipelines {
                if p != vk::Pipeline::null() {
                    d.destroy_pipeline(p, None);
                }
            }
            if self.pool != vk::DescriptorPool::null() {
                d.destroy_descriptor_pool(self.pool, None);
            }
            if self.layout != vk::PipelineLayout::null() {
                d.destroy_pipeline_layout(self.layout, None);
            }
            if self.set_layout != vk::DescriptorSetLayout::null() {
                d.destroy_descriptor_set_layout(self.set_layout, None);
            }
        }
    }
}
