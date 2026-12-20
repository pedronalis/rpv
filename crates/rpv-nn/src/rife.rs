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

/// The compiled passes in pipeline order: colour, input 0..=4, final, fit, hold, close, colour_yuv, final_420,
/// input 1..=4 padded to 32 B, colour_yuv_head0 (`rife_wgsl::passes`).
static PASSES: [&[u8]; 17] = [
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
];
const BINDINGS: u32 = 12;
/// Picture width and height, padded width and height, `zero`, `hold` flags, `matrix`, `full`, `ten` and `uv` for
/// `final_420`, then the blocks' timestep `t` (f32).
const PUSH_BYTES: usize = 44;
/// `colour_yuv` push constants: 8 shared `HEADER` words + `cx`, `cy`, `scale`, `unit`.
const PUSH_BYTES_YUV: usize = 48;
/// `colour_yuv_head0` push constants: `PUSH_BYTES_YUV` + `w_off`, `b_off`, `out_scale`, `slope`.
const PUSH_BYTES_YUV_HEAD0: usize = 64;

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
}

impl Default for RifeOptions {
    fn default() -> Self {
        Self {
            hold: rife_hold(),
            keep_block4_feat: false,
            fused_frame_in: false,
            fused_frame_out: false,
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
    step_list_from(0, head, blocks, hold)
}

pub(crate) fn step_list_from(
    head_start: usize,
    head: usize,
    blocks: [usize; 5],
    hold: bool,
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
    v.push(Step::Pass(6));
    (v, push)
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
    head_start: usize,
    fused_frame_out: bool,
    ten: bool,
    groups: Vec<[u32; 3]>,
    steps: Vec<Step>,
    push_steps: usize,
    push: [u8; PUSH_BYTES],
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
        let [w, h] = size;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(inv("picture size"));
        }
        let quads = |a: u32, b: u32| u64::from(a) * u64::from(b) * 16;
        let fused_frame_out = options.fused_frame_out && w.is_multiple_of(4);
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
        let out_bytes = if fused_frame_out {
            crate::FrameOut::layout(size, true).1
        } else {
            quads(w, h)
        };
        let mut rife_bufs = OwnedBufs::new(owner.clone());
        let aux_sizes: Vec<u64> = [
            quads(pw, ph),
            quads(pw, ph),
            feat_bytes,
            feat_bytes,
            out_bytes,
        ]
        .into_iter()
        .chain(parts[1..].iter().map(|p| p.params.len() as u64 * 4))
        .chain([quads(pw / 8, ph / 8) * 4, quads(pw / 32, ph / 32)])
        .collect();
        for bytes in aux_sizes {
            create_checked(bytes, &mut rife_bufs, &mut used)?;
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
        for i in [RGB, RGB + 1, FEAT, FEAT + 1, OUT, FIT, HOLD] {
            rife_bufs.bufs[i].1 = allocate_for(&*owner, rife_bufs.bufs[i].0, &local)?;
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
        head_bindings[head_prep.output_idx] = [rife_bufs.bufs[FEAT].0, rife_bufs.bufs[FEAT + 1].0];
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
        let (uv_init, _) = crate::FrameOut::layout(size, false);
        let half = 0.5f32.to_bits();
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
        ]
        .into_iter()
        .flat_map(|x| x.to_le_bytes());
        let push_init: [u8; PUSH_BYTES] = std::array::from_fn(|_| words.next().unwrap());

        let (head_steps, block_steps) = (
            head.steps(),
            blocks.iter().map(Plan::steps).collect::<Vec<_>>(),
        );
        let (steps, push_steps) = step_list_from(
            head_start,
            head_steps,
            block_steps.try_into().unwrap(),
            options.hold,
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
            head_start,
            fused_frame_out,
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
            size,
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
                    0 if options.fused_frame_in => None,
                    p @ 2..=5 if block_pad32[p - 1] => Some(PASSES[10 + p]),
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
                let pass_spv = if head0_meta.is_some() {
                    PASSES[16]
                } else {
                    PASSES[10]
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
                yuv.pool = d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(yuv_sets)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(image)
                                .descriptor_count(2 * yuv_sets),
                            vk::DescriptorPoolSize::default()
                                .ty(storage)
                                .descriptor_count(storage_per_set * yuv_sets),
                        ]),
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
                        d.update_descriptor_sets(&w, &[]);
                    }
                }
                r.yuv_in = Some(yuv);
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
        let (uv, _) = crate::FrameOut::layout(self.size, ten);
        self.push[32..36].copy_from_slice(&u32::from(ten).to_le_bytes());
        self.push[36..40].copy_from_slice(&((uv / 4) as u32).to_le_bytes());
    }

    /// Sets the instant between the pair's pictures that the blocks' steps recorded after it invent: `eighths`
    /// / 8, `eighths` 1..=7 (the manifest's int8 timestep code is 128 t, exact at every eighth). Starts at 4.
    pub fn set_timestep(&mut self, eighths: u32) -> Result<()> {
        if !(1..=7).contains(&eighths) {
            return Err(inv(format!(
                "timestep {eighths}/8 is not strictly between 0 and 1"
            )));
        }
        let t = eighths as f32 / 8.0;
        self.push[40..44].copy_from_slice(&t.to_bits().to_le_bytes());
        Ok(())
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
    pub fn set_frame_in(
        &mut self,
        luma: vk::ImageView,
        chroma: vk::ImageView,
        extent: [u32; 2],
        layout: vk::ImageLayout,
        ten: bool,
        crop: [u32; 2],
    ) -> Result<()> {
        crate::frame::frame_in_crop(self.size, extent, crop)?;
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
        let (steps, push_steps) =
            step_list_from(self.head_start, self.head.steps(), block_steps, self.hold());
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
        let bytes = if self.fused_frame_out {
            crate::FrameOut::layout(self.size, self.ten).1
        } else {
            u64::from(self.size[0]) * u64::from(self.size[1]) * 16
        };
        (b.0, bytes)
    }

    /// Channels, height, width of the output.
    pub fn output_size(&self) -> [u32; 3] {
        [3, self.size[1], self.size[0]]
    }

    /// For tools and tests, the buffer behind a stored vector's name: rgb0/rgb1 and head0/head1 (the previous
    /// and the newest picture), blockI_codes (block I's input, clobbered when the block runs), blockI_k2 (its
    /// output), fit, hold, final_ycc. In the activation layout (codes packed four per word).
    pub fn buffer(&self, name: &str) -> Option<(vk::Buffer, u64)> {
        let k = self.cache.newest;
        let own = |i: usize, len: u64| Some((self.buffers[i].0, len));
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
                    Step::Pass(0) if self.yuv_in.is_some() => {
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
            let guard = TempYuvPlanes::new(&self.owner, queue, queue_family, self.size)?;
            self.set_frame_in(
                guard.views[0],
                guard.views[1],
                self.size,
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
        let d = self.owner.device();
        unsafe {
            for &(buffer, memory) in &self.buffers {
                d.destroy_buffer(buffer, None);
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
