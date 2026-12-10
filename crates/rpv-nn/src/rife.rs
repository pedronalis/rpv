//! The RIFE 4.26 runner (`lab/nn/FORMAT.md`, "RIFE bundle"): the six files of the bundle as plans, the passes
//! between them (`rife_wgsl.rs`) and the pictures it keeps, as one ordered list of steps.
//!
//! The caller pushes one restored picture at a time (its buffer, bound once at creation, holds it when the
//! first step runs); the runner keeps the RGB and the head features of the previous picture, so the colour pass
//! and the head run once per picture and the pair (previous, new) runs the five blocks and the final pass.
use crate::{
    Error, Model, NN_BUDGET, Plan, Precision, Result,
    exec::{allocate_for, barrier, create_buffer, measure, one_shot},
    inv,
    rife_wgsl::{self, SCALES},
    sha256,
};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use serde_json::Value;
use std::{ops::Range, path::Path, sync::Arc};

/// The compiled passes in pipeline order: colour, input 0..=4, final, fit, hold (`rife_wgsl::passes`).
static PASSES: [&[u8]; 9] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-colour.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input0.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input1.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input2.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input3.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-input4.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-final.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-fit.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-rife-hold.spv.z")),
];
const BINDINGS: u32 = 12;
/// Picture width and height, padded width and height, `zero`, `hold`, `matrix`, `full`.
const PUSH_BYTES: usize = 32;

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

    /// `step` of the last push was recorded; `last`: it is the final pass.
    pub(crate) fn recorded(&mut self, step: Step, last: bool) {
        if step == Step::Features && self.stored == Stored::Nothing {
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
    /// A pass: 0 colour, 1 + i block i's input, 6 final, 7 fit, 8 hold.
    Pass(usize),
    Head(usize),
    /// The copy of the head output into the newest slot.
    Features,
    Block(usize, usize),
}

/// The steps for a head of `head` steps and blocks of `blocks` steps, and how many of them a pushed picture alone
/// runs (colour, head, features); the rest is the pair.
pub(crate) fn step_list(head: usize, blocks: [usize; 5], hold: bool) -> (Vec<Step>, usize) {
    let mut v = vec![Step::Pass(0)];
    v.extend((0..head).map(Step::Head));
    v.push(Step::Features);
    let push = v.len();
    for (i, &n) in blocks.iter().enumerate() {
        v.push(Step::Pass(1 + i));
        v.extend((0..n).map(|k| Step::Block(i, k)));
    }
    v.push(Step::Pass(7));
    if hold {
        v.push(Step::Pass(8));
    }
    v.push(Step::Pass(6));
    (v, push)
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
    /// Per pass, one set per slot of the newest picture.
    sets: Vec<[vk::DescriptorSet; 2]>,
    groups: Vec<[u32; 3]>,
    steps: Vec<Step>,
    push_steps: usize,
    push: [u8; PUSH_BYTES],
    size: [u32; 2],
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
        let [w, h] = size;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(inv("picture size"));
        }
        let quads = |a: u32, b: u32| u64::from(a) * u64::from(b) * 16;
        if source.1 != quads(w, h) {
            return Err(inv("source buffer is not the picture's size"));
        }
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
        let mut used = 0u64;
        // The generic loop is 80-300 times slower than the packed variants: no int8, no RIFE.
        Plan::probe(&*owner)?;
        let bank = Arc::new(crate::exec::PipelineBank::new(owner.clone())?);
        let head = Plan::new_with_bank(
            owner.clone(),
            &load(&parts[0])?,
            [pw, ph],
            Precision::Int8,
            budget,
            bank.clone(),
        )?;
        used = used.saturating_add(head.allocated_bytes());
        if head.input_shape() != [3, ph, pw]
            || head.input_packed()
            || head.input().1 != quads(pw, ph)
            || head.output_size() != [16, ph / 2 + 1, pw / 2 + 1]
        {
            return Err(inv("head: plan shapes differ from the passes"));
        }
        let mut blocks = Vec::new();
        for (i, &s) in SCALES.iter().enumerate() {
            let (gw, gh) = (pw / s, ph / s);
            let plan = Plan::new_with_bank(
                owner.clone(),
                &load(&parts[1 + i])?,
                [gw, gh],
                Precision::Int8,
                budget.saturating_sub(used),
                bank.clone(),
            )?;
            used = used.saturating_add(plan.allocated_bytes());
            let cin = rife_wgsl::kinds(i).len() as u32;
            if !plan.input_packed()
                || plan.input_shape() != [cin, gh, gw]
                || plan.input().1 != u64::from(gw * gh * cin)
                || plan.output_size() != [208, gh / 4 + 1, gw / 4 + 1]
            {
                return Err(inv(format!(
                    "block {i}: plan shapes differ from the passes"
                )));
            }
            blocks.push(plan);
        }
        let mut words = [w, h, pw, ph, 0, u32::from(hold), 0, 0]
            .into_iter()
            .flat_map(|x| x.to_le_bytes());
        let (head_steps, block_steps) = (
            head.steps(),
            blocks.iter().map(Plan::steps).collect::<Vec<_>>(),
        );
        let (steps, push_steps) = step_list(head_steps, block_steps.try_into().unwrap(), hold);
        let g = |a: u32, b: u32| [a.div_ceil(8), b.div_ceil(8), 1];
        let mut r = Rife {
            owner: owner.clone(),
            head,
            blocks,
            buffers: Vec::new(),
            pipelines: Vec::new(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            groups: std::iter::once(g(pw, ph))
                .chain(SCALES.iter().map(|&s| g(pw / s, ph / s)))
                .chain([g(w, h), [pw / 8, ph / 8, 1], g(pw / 32, ph / 32)])
                .collect(),
            steps,
            push_steps,
            push: std::array::from_fn(|_| words.next().unwrap()),
            size,
            allocated: used,
            cache: Cache::default(),
        };
        let d = owner.device();
        let limits = owner.limits();
        let feat = r.head.output().1;
        // Create all 12 RIFE-owned buffers first (5 image/feature, 5 PRM, 2 fit/hold) and
        // check their combined memory requirements against `budget` before allocating VRAM.
        let aux_sizes: Vec<u64> = [quads(pw, ph), quads(pw, ph), feat, feat, quads(w, h)]
            .into_iter()
            .chain(parts[1..].iter().map(|p| p.params.len() as u64 * 4))
            .chain([quads(pw / 8, ph / 8) * 4, quads(pw / 32, ph / 32)])
            .collect();
        for bytes in aux_sizes {
            let buf = create_buffer(d, bytes)?;
            r.buffers.push((buf, vk::DeviceMemory::null()));
            let req = unsafe { d.get_buffer_memory_requirements(buf) };
            if req.size > u64::from(limits.max_storage_buffer_range) {
                return Err(inv(
                    "a RIFE buffer exceeds the storage buffer range of the device",
                ));
            }
            used = used.saturating_add(req.size);
        }
        if used > budget {
            return Err(Error::TooLarge {
                needed: used,
                budget,
            });
        }
        r.allocated = used;
        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        for i in 0..5 {
            r.buffers[i].1 = allocate_for(&*owner, r.buffers[i].0, &local)?;
        }
        for (i, p) in parts[1..].iter().enumerate() {
            let bytes = unsafe {
                std::slice::from_raw_parts(p.params.as_ptr().cast::<u8>(), p.params.len() * 4)
            };
            r.buffers[PRM + i].1 =
                crate::exec::upload_initial(&*owner, r.buffers[PRM + i].0, bytes)?;
        }
        for i in [FIT, HOLD] {
            r.buffers[i].1 = allocate_for(&*owner, r.buffers[i].0, &local)?;
        }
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
            let cache_guard = owner
                .pipeline_cache()
                .map(|c| c.read().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            for code in PASSES {
                let words = crate::decode_spv(code)?;
                let module = d.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&words),
                    None,
                )?;
                let made = d.create_compute_pipelines(
                    cache,
                    &[vk::ComputePipelineCreateInfo::default()
                        .layout(r.layout)
                        .stage(
                            vk::PipelineShaderStageCreateInfo::default()
                                .stage(vk::ShaderStageFlags::COMPUTE)
                                .module(module)
                                .name(c"main"),
                        )],
                    None,
                );
                d.destroy_shader_module(module, None);
                r.pipelines.push(made.map_err(|(_, e)| e)?[0]);
            }
            drop(cache_guard);
            let sets = 2 * PASSES.len() as u32;
            r.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(sets)
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(sets * BINDINGS)]),
                None,
            )?;
            for pass in 0..PASSES.len() {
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
                        0 => of = vec![(11, source.0), (10, b(RGB + k)), (9, r.head.input().0)],
                        6 => of.extend(outputs(5).chain([(2, b(FIT)), (3, b(HOLD)), (10, b(OUT))])),
                        7 => of.extend(outputs(5).chain([(10, b(FIT))])),
                        8 => of = vec![(2, b(FIT)), (10, b(HOLD))],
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

    /// A name per step: colour, head.N, features, inputI, blockI.N, fit, hold, final.
    pub fn step_names(&self) -> Vec<String> {
        self.steps
            .iter()
            .map(|s| match *s {
                Step::Pass(0) => "colour".into(),
                Step::Pass(6) => "final".into(),
                Step::Pass(7) => "fit".into(),
                Step::Pass(8) => "hold".into(),
                Step::Pass(p) => format!("input{}", p - 1),
                Step::Head(k) => format!("head.{k}"),
                Step::Features => "features".into(),
                Step::Block(i, k) => format!("block{i}.{k}"),
            })
            .collect()
    }

    /// The invented picture of the last pair (written only by the last step): Y'CbCr coded / 255, unclamped,
    /// one float quad per pixel (the fourth zero), row-major, [`Rife::output_size`].
    pub fn output(&self) -> (vk::Buffer, u64) {
        let b = self.buffers[OUT];
        (b.0, u64::from(self.size[0]) * u64::from(self.size[1]) * 16)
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
        let feat = self.head.output().1;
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
    /// carries its own barriers. No submit, wait, readback, allocation or descriptor update.
    ///
    /// # Safety
    /// As [`Plan::record`]; the caller's source buffer holds the pushed picture when the colour step runs.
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
        match unsafe { self.record_steps(cb, steps, queries) } {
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

    /// [`Rife::record`]'s commands, for a range already admitted.
    unsafe fn record_steps(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
        queries: Option<(vk::QueryPool, u32)>,
    ) -> Result<()> {
        let owner = self.owner.clone();
        let d = owner.device();
        let k = self.cache.newest;
        unsafe {
            if let Some((pool, first)) = queries {
                d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, pool, first);
            }
            let mut at = steps.start;
            while at < steps.end {
                let mut end = at + 1;
                match self.steps[at] {
                    Step::Pass(p) => {
                        barrier(d, cb);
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
                    Step::Features => {
                        barrier(d, cb);
                        let (src, len) = self.head.output();
                        d.cmd_copy_buffer(
                            cb,
                            src,
                            self.buffers[FEAT + k].0,
                            &[vk::BufferCopy::default().size(len)],
                        );
                    }
                    first @ (Step::Head(s) | Step::Block(_, s)) => {
                        // Untimed, consecutive steps of one plan go in one call, with the plan's own barriers.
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
                            _ => &mut self.head,
                        };
                        plan.record(cb, s..s + (end - at), None)?;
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
                        .recorded(self.steps[i], i + 1 == self.steps.len());
                }
                at = end;
            }
            barrier(d, cb);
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
        if !self.cache.pair_handed_out() {
            let g = self.cache.generation;
            self.run(queue, queue_family, g, 0..self.push_steps)?;
            self.push(false);
        }
        if !self.cache.admitted() {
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
        match &result {
            Ok(_) => self.cache.confirm(g),
            Err(_) => self.cache.abandon(),
        }
        result
    }

    /// Records `steps`, submits, waits and confirms (abandons on an error). For tests and tools; the player
    /// records into its own command buffer. A range that does not start where the push's previous one ended
    /// is a replay, run again on what the earlier runs left: it must end at or before that point.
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
                self.record_steps(cb, steps.clone(), None)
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
                d.destroy_pipeline(p, None);
            }
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}
