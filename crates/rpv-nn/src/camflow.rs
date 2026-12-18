//! The `CamFlow v1` runner (`camflow-v1.json`): 100% in-house bidirectional midpoint flow,
//! occlusion, cadence rigidity, and stationary thin-stroke detector on Vulkan (`INT8` Tensor Cores
//! with `Fp32` fallback, automatic `/2` scaling above 1080p, 2-slot frame-ID `rgba16f` image/TMU cache,
//! and temporal `prev_flow` warm-start).
use crate::{
    ColorMatrix, Error, Model, Plan, Precision, Result,
    camflow_wgsl::{self, SCALES},
    exec::{
        PipelineBank, ScratchPool, UploadBatch, allocate_for, barrier, barrier_compute,
        create_buffer, download, memory_type, upload,
    },
    frame::{FRAME_IN_SETS, frame_in_crop},
    inv, pack, sha256,
};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

static PASSES: [&[u8]; 21] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-colour.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input0.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input1.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input2.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input3.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input0_fp32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input1_fp32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input2_fp32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input3_fp32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-pack_half.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-prev_flow_down.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-pack_flow.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-pack_meta.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-colour_yuv.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-pack_feat.spv.z")),
    include_bytes!(concat!(
        env!("OUT_DIR"),
        "/nn-camflow-colour_yuv_head0.spv.z"
    )),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-head_cnn3_img.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input0_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input1_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input2_p32.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-input3_p32.spv.z")),
];

const BUNDLE_PART_NAMES: [&str; 5] = [
    "cam_head.rpvnn",
    "cam_block0.rpvnn",
    "cam_block1.rpvnn",
    "cam_block2.rpvnn",
    "cam_block3.rpvnn",
];

/// Max file size accepted when reading bundle files from disk.
const MAX_FILE: u64 = 64 << 20;
const BINDINGS: u32 = 12;
const PUSH_BYTES: usize = 64;
const IMG_SETS: usize = 8;

/// Buffer indices inside [`CamFlow::buffers`]:
/// TMP_RGB, TMP_FEAT, PRM[0..4], PREV[0..2], HALF_FLOW, HALF_M, HALF_R, SRC_BUF, NR_BUF, DUMMY, [CNN3_WT].
const TMP_RGB: usize = 0;
const TMP_FEAT: usize = 1;
const PRM: usize = 2;
const PREV: usize = 6;
const HALF_FLOW: usize = 8;
const HALF_M: usize = 9;
const HALF_R: usize = 10;
const SRC_BUF: usize = 11;
const NR_BUF: usize = 12;
const DUMMY: usize = 13;
const CNN3_WT: usize = 14;
const LAZY_DEBUG_INDICES: [usize; 6] = [TMP_RGB, TMP_FEAT, HALF_FLOW, HALF_M, HALF_R, SRC_BUF];

fn listed_manifest_hash() -> Option<[u8; 32]> {
    include_str!("../models.sha256").lines().find_map(|line| {
        let clean = line.split('#').next().unwrap_or("").trim();
        let (hash, file) = clean.split_once(char::is_whitespace)?;
        (file.trim() == "camflow-v1.json").then(|| hex32(hash).ok())?
    })
}

fn hex32(s: &str) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    if s.len() != 64 || !s.is_ascii() {
        return Err(inv("camflow manifest: bad sha256"));
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
            .map_err(|_| inv("camflow manifest: bad sha256"))?;
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct Part {
    file: String,
    sha256: [u8; 32],
    params: Vec<f32>,
}

fn part(v: &Value) -> Result<Part> {
    let file = v["file"]
        .as_str()
        .ok_or_else(|| inv("camflow manifest: file"))?;
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return Err(inv("camflow manifest: unsafe file name"));
    }
    Ok(Part {
        file: file.into(),
        sha256: hex32(v["sha256"].as_str().unwrap_or(""))?,
        params: Vec::new(),
    })
}

fn check_out_order(arr: Option<&Vec<Value>>, out_ch: usize) -> Result<()> {
    let expected_len = out_ch * 16;
    let order = arr
        .filter(|o| o.len() == expected_len)
        .ok_or_else(|| inv("camflow manifest: block_output_order"))?;
    for (n, e) in order.iter().enumerate() {
        let get = |k: &str| e[k].as_u64().unwrap_or(99) as usize;
        let (p, s, c) = (get("phase"), get("sub"), get("ch"));
        let at = if c < 4 {
            4 * s + c
        } else if c == 4 {
            16 + s
        } else if c == 5 {
            20 + s
        } else {
            24 + (out_ch - 6) * s + (c - 6)
        };
        if p >= 4 || s >= 4 || c >= out_ch || (out_ch * 4) * p + at != n {
            return Err(inv(
                "camflow manifest: block_output_order differs from compiled shaders",
            ));
        }
    }
    Ok(())
}

fn parse_manifest(bytes: &[u8], expected: Option<&[u8; 32]>) -> Result<[Part; 5]> {
    if let Some(exp) = expected
        && sha256(bytes) != *exp
    {
        return Err(Error::Sha256Mismatch);
    }
    let m: Value =
        serde_json::from_slice(bytes).map_err(|e| inv(format!("camflow manifest: {e}")))?;
    if m["pad_multiple"] != 64 {
        return Err(inv("camflow manifest: pad_multiple != 64"));
    }
    let blocks = m["blocks"]
        .as_array()
        .filter(|b| b.len() == 4)
        .ok_or_else(|| inv("camflow manifest: expected 4 blocks"))?;
    let mut parts = vec![part(&m["head"])?];
    for (i, b) in blocks.iter().enumerate() {
        let kinds = camflow_wgsl::kinds(i);
        let differs = || inv(format!("camflow manifest: block {i} differs"));
        let out_ch = if i == 3 { 96 } else { 208 };
        let is = |key: &str, v: usize| b[key].as_u64() == Some(v as u64);
        if !(is("index", i)
            && is("s", SCALES[i] as usize)
            && is("cin", kinds.len())
            && is("output_channels", out_ch))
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
                    || ch["src"].as_u64() != Some((4 * q + c) as u64)
                    || gain.is_none()
                {
                    return Err(differs());
                }
                p.params.push(gain.unwrap() as f32);
            }
            p.params.extend([scale; 4]);
        }
        parts.push(p);
    }
    check_out_order(m["block_output_order_13"].as_array(), 13)?;
    check_out_order(m["block_output_order_6"].as_array(), 6)?;
    let out: [Part; 5] = parts.try_into().unwrap();
    for (p, expected_name) in out.iter().zip(BUNDLE_PART_NAMES) {
        if p.file != expected_name {
            return Err(inv("camflow manifest: unexpected part file name"));
        }
    }
    Ok(out)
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
            for &(buf, mem) in &self.bufs {
                if buf != vk::Buffer::null() {
                    d.destroy_buffer(buf, None);
                }
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
        }
    }
}

struct OwnedImgs {
    owner: Arc<dyn DeviceOwner>,
    items: Vec<(vk::Image, vk::DeviceMemory, vk::ImageView)>,
}

impl OwnedImgs {
    fn new(owner: Arc<dyn DeviceOwner>) -> Self {
        Self {
            owner,
            items: Vec::new(),
        }
    }
}

impl Drop for OwnedImgs {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &(img, mem, view) in &self.items {
                if view != vk::ImageView::null() {
                    d.destroy_image_view(view, None);
                }
                if img != vk::Image::null() {
                    d.destroy_image(img, None);
                }
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
        }
    }
}

struct StagePipe {
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
}

impl StagePipe {
    fn empty() -> Self {
        Self {
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
        }
    }

    fn destroy(&mut self, d: &ash::Device) {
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
        *self = Self::empty();
    }
}

/// Per-stage GPU timing breakdown returned by [`CamFlow::measure_pair_breakdown`].
#[derive(Clone, Debug)]
pub struct CamTimingReport {
    pub hot_median_ms: f64,
    pub after_idle_ms: f64,
    pub stages: Vec<(&'static str, f64)>,
}

/// Decoded Y'CbCr input endpoint for [`CamFlow::record_yuv`].
#[derive(Clone, Copy, Debug)]
pub struct CamFrameIn {
    pub id: u64,
    pub luma: vk::ImageView,
    pub chroma: vk::ImageView,
    pub extent: [u32; 2],
    pub layout: vk::ImageLayout,
    pub ten: bool,
    pub crop: [u32; 2],
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

/// Output image views written by `CamFlow::record_yuv`.
#[derive(Clone, Copy, Debug)]
pub struct CamOutput {
    pub flow_view: vk::ImageView,
    pub meta_view: vk::ImageView,
    pub global_cam: Option<[f32; 2]>,
}

/// CPU-downloaded raw half-res tensors returned by [`CamFlow::run_ycc_bufs`].
pub struct CamDebugOutputs {
    pub flow_half: Vec<f32>,
    pub m_logit: Vec<f32>,
    pub r_logit: Vec<f32>,
    pub hw: u32,
    pub hh: u32,
    pub generic_steps: usize,
    pub precision: Precision,
}

fn find_bundle_dir_for(
    camflow_env: Option<&OsStr>,
    models_env: Option<&OsStr>,
    exe: Option<&Path>,
    home: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
    cwd: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(p) = camflow_env.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_dir() {
            return Ok(p);
        }
        if let Some(dir) = p.parent()
            && p.is_file()
        {
            return Ok(dir.to_path_buf());
        }
        return Err(inv("RPV_CAMFLOW_MODEL does not point to a valid path"));
    }
    if let Some(dir) = models_env.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let candidates = [
        exe.and_then(|e| e.parent())
            .and_then(|b| b.parent())
            .map(|p| p.join("share/rpv/models")),
        local_app_data
            .filter(|v| !v.is_empty())
            .map(|d| PathBuf::from(d).join("rpv/models")),
        home.filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".local/share/rpv/models")),
        cwd.map(|c| c.join("lab/nn/camflow/bundle")),
    ];
    for dir in candidates.into_iter().flatten() {
        if dir.join("camflow-v1.json").is_file() {
            return Ok(dir);
        }
    }
    Err(inv(
        "camflow-v1.json not found; set RPV_MODELS_DIR or install models in share/rpv/models",
    ))
}

fn find_bundle_dir() -> Result<PathBuf> {
    find_bundle_dir_for(
        std::env::var_os("RPV_CAMFLOW_MODEL").as_deref(),
        std::env::var_os("RPV_MODELS_DIR").as_deref(),
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::current_dir().ok().as_deref(),
    )
}

fn load_bundle_bytes(dir: &Path) -> Result<(Vec<u8>, [Vec<u8>; 5])> {
    let read_regular = |p: &Path| -> Result<Vec<u8>> {
        let m = std::fs::metadata(p).map_err(|e| inv(format!("{}: {e}", p.display())))?;
        if !m.is_file() || m.len() > MAX_FILE {
            return Err(inv(format!("{}: invalid model file", p.display())));
        }
        std::fs::read(p).map_err(|e| inv(format!("{}: {e}", p.display())))
    };
    let man = read_regular(&dir.join("camflow-v1.json"))?;
    let mut blobs = Vec::with_capacity(5);
    for name in BUNDLE_PART_NAMES {
        blobs.push(read_regular(&dir.join(name))?);
    }
    Ok((man, blobs.try_into().unwrap()))
}

struct LazyDebugCtx {
    bank: Arc<PipelineBank>,
    scratch: Arc<ScratchPool>,
    head_model: Model,
    head_in_idx: usize,
    head_out_idx: usize,
    head_scratch: Vec<(usize, u64)>,
    budget: u64,
    sizes: [u64; 6],
}

/// GPU runner for `CamFlow v1`.
pub struct CamFlow {
    owner: Arc<dyn DeviceOwner>,
    head: Plan,
    head_wt: (vk::Buffer, vk::DeviceMemory),
    blocks: [Plan; 4],
    buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
    lazy_debug: Option<LazyDebugCtx>,
    images: Vec<(vk::Image, vk::DeviceMemory, vk::ImageView)>,
    lin_sampler: vk::Sampler,
    std_stage: StagePipe,
    p_inputs: [vk::Pipeline; 4],
    p_prev_down: vk::Pipeline,
    sets_pack_half: vk::DescriptorSet,
    sets_prev_down: [vk::DescriptorSet; 2],
    in_stage: StagePipe,
    sets_input0: [[vk::DescriptorSet; 2]; 2],
    sets_input13: [[vk::DescriptorSet; 2]; 3],
    colour_stage: StagePipe,
    sets_colour: [vk::DescriptorSet; 2],
    yuv_stage: StagePipe,
    yuv_sets: [[vk::DescriptorSet; FRAME_IN_SETS]; 2],
    yuv_head0_stage: StagePipe,
    yuv_head0_sets: [[vk::DescriptorSet; FRAME_IN_SETS]; 2],
    head0_push: Option<[u32; 4]>,
    unfused_head: bool,
    yuv_next: [usize; 2],
    feat_stage: StagePipe,
    sets_pack_feat: [vk::DescriptorSet; 2],
    feat_cnn3_stage: StagePipe,
    sets_feat_cnn3: [vk::DescriptorSet; 2],
    flow_pack_stage: StagePipe,
    flow_pack_sets: Vec<[vk::DescriptorSet; 2]>,
    meta_pack_stage: StagePipe,
    meta_pack_sets: Vec<[vk::DescriptorSet; 2]>,
    img_pack_next: usize,
    size: [u32; 2],
    internal: [u32; 2],
    padded: [u32; 2],
    cam_scale: u32,
    precision: Precision,
    allocated: u64,
    slots: [Option<u64>; 2],
    last_pair_b: Option<u64>,
    last_cam: Option<[f32; 2]>,
    has_prev: bool,
    prev_slot: usize,
    imgs_ready: bool,
}

impl CamFlow {
    /// Load default `CamFlow v1` bundle (on-disk verified manifest or embedded fallback) for source `size`.
    pub fn new(owner: Arc<dyn DeviceOwner>, size: [u32; 2], budget: u64) -> Result<Self> {
        Self::new_with_bank(owner, size, budget, None)
    }

    /// Load default `CamFlow v1` bundle, optionally reusing a shared [`PipelineBank`].
    pub fn new_with_bank(
        owner: Arc<dyn DeviceOwner>,
        size: [u32; 2],
        budget: u64,
        bank: Option<Arc<PipelineBank>>,
    ) -> Result<Self> {
        let dir = find_bundle_dir()?;
        let expected_sha = listed_manifest_hash();
        Self::build(owner, &dir, expected_sha.as_ref(), size, budget, None, bank)
    }

    /// Load `CamFlow v1` from an explicit directory (and optional precision override) for testing/tools.
    pub fn from_dir(
        owner: Arc<dyn DeviceOwner>,
        dir: &Path,
        size: [u32; 2],
        budget: u64,
        precision: Option<Precision>,
    ) -> Result<Self> {
        Self::build(owner, dir, None, size, budget, precision, None)
    }

    fn build(
        owner: Arc<dyn DeviceOwner>,
        dir: &Path,
        expected_manifest_sha: Option<&[u8; 32]>,
        size: [u32; 2],
        budget: u64,
        precision_override: Option<Precision>,
        shared_bank: Option<Arc<PipelineBank>>,
    ) -> Result<Self> {
        let [w, h] = size;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(inv("camflow: invalid picture size"));
        }
        let cam_scale = if w > 1920 || h > 1088 { 2 } else { 1 };
        let iw = w.div_ceil(cam_scale);
        let ih = h.div_ceil(cam_scale);
        let pw = iw.div_ceil(64) * 64;
        let ph = ih.div_ceil(64) * 64;

        let precision = precision_override.unwrap_or_else(|| {
            if owner.int8_dot_enabled() {
                Precision::Int8
            } else {
                Precision::Fp32
            }
        });
        let fp32 = precision == Precision::Fp32;

        let (man_bytes, blobs) = load_bundle_bytes(dir)?;
        let parts = parse_manifest(&man_bytes, expected_manifest_sha)?;
        let head_model = Model::parse(&blobs[0], &parts[0].sha256)?;
        let block_models = [
            Model::parse(&blobs[1], &parts[1].sha256)?,
            Model::parse(&blobs[2], &parts[2].sha256)?,
            Model::parse(&blobs[3], &parts[3].sha256)?,
            Model::parse(&blobs[4], &parts[4].sha256)?,
        ];

        let bank = match shared_bank {
            Some(b) => b,
            None => Arc::new(PipelineBank::new(owner.clone())?),
        };
        let head_prep = Plan::prepare(&*owner, &head_model, [pw, ph], precision, budget, true)?;
        let head_in_idx = head_prep.layout.buffer_of[0];
        let quads = |a: u32, b: u32| u64::from(a) * u64::from(b) * 16;
        if head_prep.input_shape != [3, ph, pw]
            || head_prep.input_packed
            || head_in_idx == usize::MAX
            || head_in_idx == head_prep.output_idx
            || head_prep.layout.buffer_bytes[head_in_idx] != quads(pw, ph)
            || head_prep.output_size != [16, ph / 2 + 1, pw / 2 + 1]
        {
            return Err(inv("camflow head: plan shapes mismatch"));
        }

        let mut block_preps = Vec::with_capacity(4);
        for (i, (&s, model)) in SCALES.iter().zip(&block_models).enumerate() {
            let (gw, gh) = (pw / s, ph / s);
            let expected_cout = if i == 3 { 96 } else { 208 };
            let prep = Plan::prepare_pad32(&*owner, model, [gw, gh], precision, budget, false)?;
            let cin = camflow_wgsl::kinds(i).len() as u32;
            let expected_in_bytes = if fp32 {
                u64::from(gw) * u64::from(gh) * u64::from(cin.div_ceil(4)) * 16
            } else if prep.pad_input_32 {
                u64::from(gw) * u64::from(gh) * 32
            } else {
                u64::from(gw) * u64::from(gh) * u64::from(cin)
            };
            let in_buf_idx = if fp32 {
                prep.layout.buffer_of[0]
            } else {
                prep.layout.packed_of[0]
            };
            if prep.input_packed == fp32
                || prep.input_shape != [cin, gh, gw]
                || in_buf_idx == usize::MAX
                || prep.layout.buffer_bytes[in_buf_idx] != expected_in_bytes
                || prep.output_size != [expected_cout, gh / 4 + 1, gw / 4 + 1]
            {
                return Err(inv(format!("camflow block {i}: plan shapes mismatch")));
            }
            block_preps.push(prep);
        }

        let mut head_scratch: Vec<(usize, u64)> = head_prep
            .layout
            .buffer_bytes
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx != head_in_idx && idx != head_prep.output_idx)
            .map(|(idx, &sz)| (idx, sz))
            .collect();
        head_scratch.sort_by_key(|a| std::cmp::Reverse(a.1));

        let mut block_scratches: Vec<Vec<(usize, u64)>> = Vec::with_capacity(4);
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
                return Err(inv("camflow buffer exceeds max_storage_buffer_range"));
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
        let half_texels = u64::from(pw / 2) * u64::from(ph / 2);
        let prev_bytes = u64::from(pw / 16) * u64::from(ph / 16) * 16;
        let cnn3_wt_words: Option<Vec<u32>> = if !fp32
            && head_prep.generic == 0
            && head_prep.step_count() >= 2
            && let Some(last_node) = head_model.nodes.last()
            && matches!(
                last_node.op,
                crate::Op::Conv2d {
                    cin: 16,
                    cout: 16,
                    k: 2,
                    stride: 1,
                    pad: 1,
                    dilation: 1,
                    groups: 1
                }
            )
            && let (Some(w_c), Some(s_act)) = (last_node.weight, last_node.int8)
        {
            let w = &head_model.consts[w_c].data;
            let (q, scales) = crate::quant::quantise_weights(w, 16);
            let mut words = crate::quant::pack_int8_conv(&q, 16, 16, 2);
            words.extend(scales.iter().map(|&s| (s_act * s).to_bits()));
            if let Some(b_c) = last_node.bias {
                words.extend(
                    head_model.consts[b_c].data[..16]
                        .iter()
                        .map(|x| x.to_bits()),
                );
            } else {
                words.extend([0u32; 16]);
            }
            Some(words)
        } else {
            None
        };
        let unfused_head = std::env::var_os("RPV_CAMFLOW_UNFUSED_HEAD").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        let head_has_scratch = |idx: usize| head_scratch.iter().any(|&(s_idx, _)| s_idx == idx);
        let can_fuse_head0 = !fp32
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
        let can_fuse_cnn3 = cnn3_wt_words.is_some()
            && head_prep
                .step_src_buf(head_prep.step_count() - 1)
                .is_some_and(head_has_scratch);
        let lazy_debug = !fp32 && !unfused_head && can_fuse_head0 && can_fuse_cnn3;

        let mut aux = OwnedBufs::new(owner.clone());
        let aux_sizes: [u64; 14] = [
            quads(pw, ph),
            feat_bytes,
            parts[1].params.len() as u64 * 4,
            parts[2].params.len() as u64 * 4,
            parts[3].params.len() as u64 * 4,
            parts[4].params.len() as u64 * 4,
            prev_bytes,
            prev_bytes,
            half_texels * 16,
            half_texels * 4,
            half_texels * 4,
            quads(w, h),
            (iw.div_ceil(2) as u64) * (ih.div_ceil(2) as u64) * 4,
            16,
        ];
        for (idx, &bytes) in aux_sizes.iter().enumerate() {
            if lazy_debug && LAZY_DEBUG_INDICES.contains(&idx) {
                aux.bufs
                    .push((vk::Buffer::null(), vk::DeviceMemory::null()));
            } else {
                create_checked(bytes, &mut aux, &mut used)?;
            }
        }
        if let Some(ref words) = cnn3_wt_words {
            create_checked(words.len() as u64 * 4, &mut aux, &mut used)?;
        }

        // 4 optimal-tiled 2D images: pic[0..2] (rgba8unorm, 4 B/px), feat[0..2] (rgba16f)
        let img_formats = [
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::Format::R16G16B16A16_SFLOAT,
        ];
        let mut owned_imgs = OwnedImgs::new(owner.clone());
        let mut img_reqs = Vec::with_capacity(4);
        for fmt in img_formats {
            let img_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(fmt)
                .extent(vk::Extent3D {
                    width: pw,
                    height: ph,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let img = unsafe { d.create_image(&img_info, None)? };
            owned_imgs
                .items
                .push((img, vk::DeviceMemory::null(), vk::ImageView::null()));
            let req = unsafe { d.get_image_memory_requirements(img) };
            img_reqs.push((fmt, req));
            used = used.saturating_add(req.size);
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
        for i in [
            TMP_RGB,
            TMP_FEAT,
            PREV,
            PREV + 1,
            HALF_FLOW,
            HALF_M,
            HALF_R,
            SRC_BUF,
            NR_BUF,
            DUMMY,
        ] {
            if aux.bufs[i].0 != vk::Buffer::null() {
                aux.bufs[i].1 = allocate_for(&*owner, aux.bufs[i].0, &local)?;
            }
        }
        let mem_props = owner.memory();
        for (idx, (fmt, req)) in img_reqs.into_iter().enumerate() {
            let ty = memory_type(&mem_props, req.memory_type_bits, &local)
                .ok_or_else(|| inv("camflow: no device-local image memory"))?;
            let mem = unsafe {
                d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ty),
                    None,
                )?
            };
            owned_imgs.items[idx].1 = mem;
            unsafe { d.bind_image_memory(owned_imgs.items[idx].0, mem, 0)? };
            owned_imgs.items[idx].2 = unsafe {
                d.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(owned_imgs.items[idx].0)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(fmt)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            level_count: 1,
                            layer_count: 1,
                            ..Default::default()
                        }),
                    None,
                )?
            };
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
            for i in 0..4 {
                aux.bufs[PRM + i].1 = allocate_for(&*owner, aux.bufs[PRM + i].0, &local)?;
            }
            let mut batch = UploadBatch::new();
            batch.push(owned_weights.bufs[0].0, blob_bytes(&head_prep.blob));
            for (i, prep) in block_preps.iter().enumerate() {
                batch.push(owned_weights.bufs[1 + i].0, blob_bytes(&prep.blob));
            }
            for (i, p) in parts[1..].iter().enumerate() {
                batch.push(aux.bufs[PRM + i].0, param_bytes(p));
            }
            if let Some(ref w) = cnn3_wt_words {
                aux.bufs[CNN3_WT].1 = allocate_for(&*owner, aux.bufs[CNN3_WT].0, &local)?;
                let wb: &[u8] =
                    unsafe { std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 4) };
                batch.push(aux.bufs[CNN3_WT].0, wb);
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
                aux.bufs[PRM + i].1 =
                    crate::exec::upload_initial(&*owner, aux.bufs[PRM + i].0, param_bytes(p))?;
            }
            if let Some(ref w) = cnn3_wt_words {
                let wb: &[u8] =
                    unsafe { std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 4) };
                aux.bufs[CNN3_WT].1 =
                    crate::exec::upload_initial(&*owner, aux.bufs[CNN3_WT].0, wb)?;
            }
        }

        let scratch = Arc::new(scratch);
        let mut head_wt_guard = OwnedBufs::new(owner.clone());
        head_wt_guard.bufs.push(owned_weights.bufs.remove(0));
        let head_wt_buf = head_wt_guard.bufs[0].0;
        let buf_or_dummy = |idx: usize| {
            if aux.bufs[idx].0 != vk::Buffer::null() {
                aux.bufs[idx].0
            } else {
                aux.bufs[DUMMY].0
            }
        };
        let mut head_bindings =
            vec![[vk::Buffer::null(); 2]; head_prep.layout.buffer_bytes.len() + 1];
        head_bindings[head_prep.weights] = [head_wt_buf, head_wt_buf];
        head_bindings[head_in_idx] = [buf_or_dummy(TMP_RGB), buf_or_dummy(TMP_RGB)];
        head_bindings[head_prep.output_idx] = [buf_or_dummy(TMP_FEAT), buf_or_dummy(TMP_FEAT)];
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
        let head_cnn3_src_buf = if can_fuse_cnn3 {
            head_prep
                .step_src_buf(head_prep.step_count() - 1)
                .map(|src_idx| head_bindings[src_idx][0])
        } else {
            None
        };
        let head_out_idx = head_prep.output_idx;
        let head = Plan::finalize(
            owner.clone(),
            bank.clone(),
            Some(scratch.clone()),
            head_prep,
            head_bindings,
            Vec::new(),
            0,
        )?;
        let lazy_ctx = if lazy_debug {
            Some(LazyDebugCtx {
                bank: bank.clone(),
                scratch: scratch.clone(),
                head_model,
                head_in_idx,
                head_out_idx,
                head_scratch,
                budget,
                sizes: LAZY_DEBUG_INDICES.map(|idx| aux_sizes[idx]),
            })
        } else {
            None
        };

        let block_pad32: [bool; 4] = [
            block_preps[0].pad_input_32,
            block_preps[1].pad_input_32,
            block_preps[2].pad_input_32,
            block_preps[3].pad_input_32,
        ];
        let mut blocks_vec = Vec::with_capacity(4);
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
            blocks_vec.push(Plan::finalize(
                owner.clone(),
                bank.clone(),
                Some(scratch.clone()),
                prep,
                bindings,
                vec![out_pair, wt_pair],
                0,
            )?);
        }
        let blocks: [Plan; 4] = blocks_vec.try_into().ok().unwrap();

        let lin_sampler = unsafe {
            d.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            )?
        };

        let mut std_stage = StagePipe::empty();
        let mut p_inputs = [vk::Pipeline::null(); 4];
        let mut p_prev_down = vk::Pipeline::null();
        let mut in_stage = StagePipe::empty();
        let mut colour_stage = StagePipe::empty();
        let mut yuv_stage = StagePipe::empty();
        let mut yuv_head0_stage = StagePipe::empty();
        let mut feat_stage = StagePipe::empty();
        let mut feat_cnn3_stage = StagePipe::empty();
        let mut flow_pack_stage = StagePipe::empty();
        let mut meta_pack_stage = StagePipe::empty();

        let make_layouts_push = |spec: &[(u32, vk::DescriptorType)],
                                 push_bytes: usize|
         -> Result<(vk::DescriptorSetLayout, vk::PipelineLayout)> {
            let b: Vec<_> = spec
                .iter()
                .map(|&(binding, ty)| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(ty)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let sl = unsafe {
                d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b),
                    None,
                )?
            };
            let pl = unsafe {
                d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[sl])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(push_bytes as u32)]),
                    None,
                )
            };
            match pl {
                Ok(pl) => Ok((sl, pl)),
                Err(e) => {
                    unsafe { d.destroy_descriptor_set_layout(sl, None) };
                    Err(e.into())
                }
            }
        };
        let make_layouts = |spec: &[(u32, vk::DescriptorType)]| make_layouts_push(spec, PUSH_BYTES);
        let alloc_sets = |pool: vk::DescriptorPool,
                          sl: vk::DescriptorSetLayout,
                          n: usize|
         -> Result<Vec<vk::DescriptorSet>> {
            Ok(unsafe {
                d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&vec![sl; n]),
                )?
            })
        };

        let st_ty = vk::DescriptorType::STORAGE_BUFFER;
        let si_ty = vk::DescriptorType::STORAGE_IMAGE;
        let tex_ty = vk::DescriptorType::SAMPLED_IMAGE;
        let smp_ty = vk::DescriptorType::SAMPLER;

        let init_res: Result<_> = (|| {
            // 1. Standard storage stage (`pack_half`, `prev_flow_down`: 3 sets)
            let std_spec: Vec<_> = (0..BINDINGS).map(|i| (i, st_ty)).collect();
            (std_stage.set_layout, std_stage.layout) = make_layouts(&std_spec)?;
            std_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(3)
                        .pool_sizes(&[vk::DescriptorPoolSize::default()
                            .ty(st_ty)
                            .descriptor_count(3 * BINDINGS)]),
                    None,
                )?
            };
            let mut sit = alloc_sets(std_stage.pool, std_stage.set_layout, 3)?.into_iter();
            let b = |idx: usize| {
                if aux.bufs[idx].0 != vk::Buffer::null() {
                    aux.bufs[idx].0
                } else {
                    aux.bufs[DUMMY].0
                }
            };
            let write_bufs = |set: vk::DescriptorSet, pairs: &[(u32, vk::Buffer)]| {
                let infos: Vec<_> = pairs
                    .iter()
                    .map(|&(_, buf)| {
                        vk::DescriptorBufferInfo::default()
                            .buffer(buf)
                            .range(vk::WHOLE_SIZE)
                    })
                    .collect();
                let writes: Vec<_> = pairs
                    .iter()
                    .zip(&infos)
                    .map(|(&(binding, _), info)| {
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(binding)
                            .descriptor_type(st_ty)
                            .buffer_info(std::slice::from_ref(info))
                    })
                    .collect();
                unsafe { d.update_descriptor_sets(&writes, &[]) };
            };
            let sph = sit.next().unwrap();
            write_bufs(
                sph,
                &[
                    (4, blocks[0].output().0),
                    (5, blocks[1].output().0),
                    (6, blocks[2].output().0),
                    (7, blocks[3].output().0),
                    (8, b(HALF_M)),
                    (9, b(HALF_R)),
                    (10, b(HALF_FLOW)),
                ],
            );
            let spd0 = sit.next().unwrap();
            let spd1 = sit.next().unwrap();
            for (spd, pslot) in [(spd0, PREV), (spd1, PREV + 1)] {
                write_bufs(
                    spd,
                    &[
                        (4, blocks[0].output().0),
                        (5, blocks[1].output().0),
                        (6, blocks[2].output().0),
                        (7, blocks[3].output().0),
                        (11, b(pslot)),
                    ],
                );
            }

            // 2. Input stage (`input0..3`: 4 sampled images, 4 storage tmp/prev, 1 sampler, 2 storage prm/dst; 10 sets)
            let in_spec = [
                (0, tex_ty),
                (1, tex_ty),
                (2, tex_ty),
                (3, tex_ty),
                (4, st_ty),
                (5, st_ty),
                (6, st_ty),
                (7, st_ty),
                (8, smp_ty),
                (9, st_ty),
                (10, st_ty),
            ];
            (in_stage.set_layout, in_stage.layout) = make_layouts(&in_spec)?;
            in_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(10)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(tex_ty)
                                .descriptor_count(40),
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(60),
                            vk::DescriptorPoolSize::default()
                                .ty(smp_ty)
                                .descriptor_count(10),
                        ]),
                    None,
                )?
            };
            let mut init_it = alloc_sets(in_stage.pool, in_stage.set_layout, 10)?.into_iter();
            let pic_v = [owned_imgs.items[0].2, owned_imgs.items[1].2];
            let feat_v = [owned_imgs.items[2].2, owned_imgs.items[3].2];
            let write_texs = |set: vk::DescriptorSet, views: &[(u32, vk::ImageView)]| {
                let infos: Vec<_> = views
                    .iter()
                    .map(|&(_, v)| {
                        vk::DescriptorImageInfo::default()
                            .image_view(v)
                            .image_layout(vk::ImageLayout::GENERAL)
                    })
                    .collect();
                let writes: Vec<_> = views
                    .iter()
                    .zip(&infos)
                    .map(|(&(binding, _), inf)| {
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(binding)
                            .descriptor_type(tex_ty)
                            .image_info(std::slice::from_ref(inf))
                    })
                    .collect();
                unsafe { d.update_descriptor_sets(&writes, &[]) };
            };
            let smp_inf = [vk::DescriptorImageInfo::default().sampler(lin_sampler)];
            let mut si0 = [[vk::DescriptorSet::null(); 2]; 2];
            for (ab, pair_sets) in si0.iter_mut().enumerate() {
                let (s0, s1) = (ab, 1 - ab);
                for (prev_s, dst_s) in pair_sets.iter_mut().enumerate() {
                    let s = init_it.next().unwrap();
                    write_texs(
                        s,
                        &[
                            (0, pic_v[s0]),
                            (1, pic_v[s1]),
                            (2, feat_v[s0]),
                            (3, feat_v[s1]),
                        ],
                    );
                    write_bufs(
                        s,
                        &[
                            (7, b(PREV + prev_s)),
                            (9, b(PRM)),
                            (10, blocks[0].input().0),
                        ],
                    );
                    *dst_s = s;
                }
            }
            let mut si13 = [[vk::DescriptorSet::null(); 2]; 3];
            for i in 1..4usize {
                for (ab, dst_s) in si13[i - 1].iter_mut().enumerate() {
                    let (s0, s1) = (ab, 1 - ab);
                    let s = init_it.next().unwrap();
                    write_texs(
                        s,
                        &[
                            (0, pic_v[s0]),
                            (1, pic_v[s1]),
                            (2, feat_v[s0]),
                            (3, feat_v[s1]),
                        ],
                    );
                    let mut bl = vec![(9, b(PRM + i)), (10, blocks[i].input().0)];
                    for (j, blk) in blocks.iter().enumerate().take(i) {
                        bl.push((4 + j as u32, blk.output().0));
                    }
                    write_bufs(s, &bl);
                    let ws = [vk::WriteDescriptorSet::default()
                        .dst_set(s)
                        .dst_binding(8)
                        .descriptor_type(smp_ty)
                        .image_info(&smp_inf)];
                    unsafe { d.update_descriptor_sets(&ws, &[]) };
                    *dst_s = s;
                }
            }

            // 3. Colour buffer stage (`colour`: 2 sets)
            (colour_stage.set_layout, colour_stage.layout) =
                make_layouts(&[(0, st_ty), (1, st_ty), (2, si_ty)])?;
            colour_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(2)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(4),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(2),
                        ]),
                    None,
                )?
            };
            let cs = alloc_sets(colour_stage.pool, colour_stage.set_layout, 2)?;
            for (k, &s) in cs.iter().enumerate() {
                write_bufs(s, &[(0, b(SRC_BUF)), (1, b(TMP_RGB))]);
                let inf = [vk::DescriptorImageInfo::default()
                    .image_view(pic_v[k])
                    .image_layout(vk::ImageLayout::GENERAL)];
                let w = [vk::WriteDescriptorSet::default()
                    .dst_set(s)
                    .dst_binding(2)
                    .descriptor_type(si_ty)
                    .image_info(&inf)];
                unsafe { d.update_descriptor_sets(&w, &[]) };
            }

            // 4. colour_yuv stage (2 SAMPLED_IMAGE + 1 STORAGE_BUFFER + 1 STORAGE_IMAGE)
            (yuv_stage.set_layout, yuv_stage.layout) =
                make_layouts(&[(0, tex_ty), (1, tex_ty), (2, st_ty), (3, si_ty)])?;
            let yuv_total = (2 * FRAME_IN_SETS) as u32;
            yuv_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(yuv_total)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(tex_ty)
                                .descriptor_count(2 * yuv_total),
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(yuv_total),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(yuv_total),
                        ]),
                    None,
                )?
            };
            let mut yit =
                alloc_sets(yuv_stage.pool, yuv_stage.set_layout, yuv_total as usize)?.into_iter();
            let mut yuv_sets = [[vk::DescriptorSet::null(); FRAME_IN_SETS]; 2];
            for (k, slot_sets) in yuv_sets.iter_mut().enumerate() {
                let p_inf = [vk::DescriptorImageInfo::default()
                    .image_view(pic_v[k])
                    .image_layout(vk::ImageLayout::GENERAL)];
                for s in slot_sets.iter_mut() {
                    *s = yit.next().unwrap();
                    write_bufs(*s, &[(2, b(TMP_RGB))]);
                    let w = [vk::WriteDescriptorSet::default()
                        .dst_set(*s)
                        .dst_binding(3)
                        .descriptor_type(si_ty)
                        .image_info(&p_inf)];
                    unsafe { d.update_descriptor_sets(&w, &[]) };
                }
            }

            // 4b. fused colour_yuv_head0 stage (2 SAMPLED_IMAGE + 2 STORAGE_BUFFER + 1 STORAGE_IMAGE)
            let mut yuv_head0_sets = [[vk::DescriptorSet::null(); FRAME_IN_SETS]; 2];
            if let Some((head0_out_buf, _)) = head0_meta {
                (yuv_head0_stage.set_layout, yuv_head0_stage.layout) = make_layouts_push(
                    &[(0, tex_ty), (1, tex_ty), (2, st_ty), (3, st_ty), (4, si_ty)],
                    PUSH_BYTES + 16,
                )?;
                yuv_head0_stage.pool = unsafe {
                    d.create_descriptor_pool(
                        &vk::DescriptorPoolCreateInfo::default()
                            .max_sets(yuv_total)
                            .pool_sizes(&[
                                vk::DescriptorPoolSize::default()
                                    .ty(tex_ty)
                                    .descriptor_count(2 * yuv_total),
                                vk::DescriptorPoolSize::default()
                                    .ty(st_ty)
                                    .descriptor_count(2 * yuv_total),
                                vk::DescriptorPoolSize::default()
                                    .ty(si_ty)
                                    .descriptor_count(yuv_total),
                            ]),
                        None,
                    )?
                };
                let mut yh_it = alloc_sets(
                    yuv_head0_stage.pool,
                    yuv_head0_stage.set_layout,
                    yuv_total as usize,
                )?
                .into_iter();
                for (k, slot_sets) in yuv_head0_sets.iter_mut().enumerate() {
                    let p_inf = [vk::DescriptorImageInfo::default()
                        .image_view(pic_v[k])
                        .image_layout(vk::ImageLayout::GENERAL)];
                    for s in slot_sets.iter_mut() {
                        *s = yh_it.next().unwrap();
                        write_bufs(*s, &[(2, head_wt_buf), (3, head0_out_buf)]);
                        let w = [vk::WriteDescriptorSet::default()
                            .dst_set(*s)
                            .dst_binding(4)
                            .descriptor_type(si_ty)
                            .image_info(&p_inf)];
                        unsafe { d.update_descriptor_sets(&w, &[]) };
                    }
                }
            }

            // 5. pack_feat stage (`pack_feat`: 2 sets)
            (feat_stage.set_layout, feat_stage.layout) = make_layouts(&[(0, st_ty), (1, si_ty)])?;
            feat_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(2)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(2),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(2),
                        ]),
                    None,
                )?
            };
            let fs = alloc_sets(feat_stage.pool, feat_stage.set_layout, 2)?;
            for (k, &s) in fs.iter().enumerate() {
                write_bufs(s, &[(0, b(TMP_FEAT))]);
                let inf = [vk::DescriptorImageInfo::default()
                    .image_view(feat_v[k])
                    .image_layout(vk::ImageLayout::GENERAL)];
                let w = [vk::WriteDescriptorSet::default()
                    .dst_set(s)
                    .dst_binding(1)
                    .descriptor_type(si_ty)
                    .image_info(&inf)];
                unsafe { d.update_descriptor_sets(&w, &[]) };
            }

            // 5b. fused head.cnn3 + pack_feat stage (`head_cnn3_img`: 2 sets)
            let mut sets_feat_cnn3 = [vk::DescriptorSet::null(); 2];
            if let Some(src_buf) = head_cnn3_src_buf {
                (feat_cnn3_stage.set_layout, feat_cnn3_stage.layout) =
                    make_layouts(&[(0, st_ty), (1, st_ty), (2, si_ty)])?;
                feat_cnn3_stage.pool = unsafe {
                    d.create_descriptor_pool(
                        &vk::DescriptorPoolCreateInfo::default()
                            .max_sets(2)
                            .pool_sizes(&[
                                vk::DescriptorPoolSize::default()
                                    .ty(st_ty)
                                    .descriptor_count(4),
                                vk::DescriptorPoolSize::default()
                                    .ty(si_ty)
                                    .descriptor_count(2),
                            ]),
                        None,
                    )?
                };
                let fc = alloc_sets(feat_cnn3_stage.pool, feat_cnn3_stage.set_layout, 2)?;
                for (k, &s) in fc.iter().enumerate() {
                    write_bufs(s, &[(0, src_buf), (1, b(CNN3_WT))]);
                    let inf = [vk::DescriptorImageInfo::default()
                        .image_view(feat_v[k])
                        .image_layout(vk::ImageLayout::GENERAL)];
                    let w = [vk::WriteDescriptorSet::default()
                        .dst_set(s)
                        .dst_binding(2)
                        .descriptor_type(si_ty)
                        .image_info(&inf)];
                    unsafe { d.update_descriptor_sets(&w, &[]) };
                }
                sets_feat_cnn3 = [fc[0], fc[1]];
            }

            // 6a. pack_flow stage (`pack_flow`: 2 SAMPLED_IMAGE + 5 STORAGE_BUFFER + 1 STORAGE_IMAGE + 1 SAMPLER)
            (flow_pack_stage.set_layout, flow_pack_stage.layout) = make_layouts(&[
                (0, tex_ty),
                (1, tex_ty),
                (4, st_ty),
                (5, st_ty),
                (6, st_ty),
                (7, st_ty),
                (8, si_ty),
                (9, st_ty),
                (10, smp_ty),
            ])?;
            let img_total = (2 * IMG_SETS) as u32;
            flow_pack_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(img_total)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(tex_ty)
                                .descriptor_count(2 * img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(5 * img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(smp_ty)
                                .descriptor_count(img_total),
                        ]),
                    None,
                )?
            };
            let mut fit = alloc_sets(
                flow_pack_stage.pool,
                flow_pack_stage.set_layout,
                img_total as usize,
            )?
            .into_iter();
            let mut flow_pack_sets = Vec::with_capacity(IMG_SETS);
            for _ in 0..IMG_SETS {
                let pair = [fit.next().unwrap(), fit.next().unwrap()];
                for (ab, &s) in pair.iter().enumerate() {
                    let (s0, s1) = (ab, 1 - ab);
                    write_texs(s, &[(0, pic_v[s0]), (1, pic_v[s1])]);
                    write_bufs(
                        s,
                        &[
                            (4, blocks[0].output().0),
                            (5, blocks[1].output().0),
                            (6, blocks[2].output().0),
                            (7, blocks[3].output().0),
                            (9, b(NR_BUF)),
                        ],
                    );
                    let ws = [vk::WriteDescriptorSet::default()
                        .dst_set(s)
                        .dst_binding(10)
                        .descriptor_type(smp_ty)
                        .image_info(&smp_inf)];
                    unsafe { d.update_descriptor_sets(&ws, &[]) };
                }
                flow_pack_sets.push(pair);
            }

            // 6b. pack_meta stage (`pack_meta`: 2 SAMPLED_IMAGE + 2 STORAGE_BUFFER + 1 STORAGE_IMAGE + 1 SAMPLER)
            (meta_pack_stage.set_layout, meta_pack_stage.layout) = make_layouts(&[
                (0, tex_ty),
                (1, tex_ty),
                (7, st_ty),
                (8, st_ty),
                (9, si_ty),
                (10, smp_ty),
            ])?;
            meta_pack_stage.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(img_total)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(tex_ty)
                                .descriptor_count(2 * img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(2 * img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(img_total),
                            vk::DescriptorPoolSize::default()
                                .ty(smp_ty)
                                .descriptor_count(img_total),
                        ]),
                    None,
                )?
            };
            let mut mit = alloc_sets(
                meta_pack_stage.pool,
                meta_pack_stage.set_layout,
                img_total as usize,
            )?
            .into_iter();
            let mut meta_pack_sets = Vec::with_capacity(IMG_SETS);
            for _ in 0..IMG_SETS {
                let pair = [mit.next().unwrap(), mit.next().unwrap()];
                for (ab, &s) in pair.iter().enumerate() {
                    let (s0, s1) = (ab, 1 - ab);
                    write_texs(s, &[(0, pic_v[s0]), (1, pic_v[s1])]);
                    write_bufs(s, &[(7, blocks[3].output().0), (8, b(NR_BUF))]);
                    let ws = [vk::WriteDescriptorSet::default()
                        .dst_set(s)
                        .dst_binding(10)
                        .descriptor_type(smp_ty)
                        .image_info(&smp_inf)];
                    unsafe { d.update_descriptor_sets(&ws, &[]) };
                }
                meta_pack_sets.push(pair);
            }

            let mut pipe_jobs: Vec<(Vec<u32>, vk::PipelineLayout)> = vec![
                (crate::decode_spv(PASSES[9])?, std_stage.layout),
                (crate::decode_spv(PASSES[10])?, std_stage.layout),
            ];
            for flag in block_pad32.iter().enumerate() {
                let (i, &pad32) = flag;
                let pass_idx = if fp32 {
                    5 + i
                } else if pad32 {
                    17 + i
                } else {
                    1 + i
                };
                pipe_jobs.push((crate::decode_spv(PASSES[pass_idx])?, in_stage.layout));
            }
            pipe_jobs.push((crate::decode_spv(PASSES[0])?, colour_stage.layout));
            pipe_jobs.push((crate::decode_spv(PASSES[13])?, yuv_stage.layout));
            let yuv_head0_slot = if yuv_head0_stage.layout != vk::PipelineLayout::null() {
                let s = pipe_jobs.len();
                pipe_jobs.push((crate::decode_spv(PASSES[15])?, yuv_head0_stage.layout));
                Some(s)
            } else {
                None
            };
            pipe_jobs.push((crate::decode_spv(PASSES[14])?, feat_stage.layout));
            let feat_cnn3_slot = if feat_cnn3_stage.layout != vk::PipelineLayout::null() {
                let s = pipe_jobs.len();
                pipe_jobs.push((crate::decode_spv(PASSES[16])?, feat_cnn3_stage.layout));
                Some(s)
            } else {
                None
            };
            pipe_jobs.push((crate::decode_spv(PASSES[11])?, flow_pack_stage.layout));
            pipe_jobs.push((crate::decode_spv(PASSES[12])?, meta_pack_stage.layout));
            let pipe_specs: Vec<rpv_image_vk::production::ComputePipelineSpec<'_>> = pipe_jobs
                .iter()
                .map(
                    |(words, layout)| rpv_image_vk::production::ComputePipelineSpec {
                        layout: *layout,
                        words,
                        entry: c"main",
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    },
                )
                .collect();
            let built_pipes = unsafe {
                rpv_image_vk::production::compile_compute_pipelines_cached(
                    &*owner,
                    &pipe_specs,
                    false,
                )
            }?;
            std_stage.pipeline = built_pipes[0];
            p_prev_down = built_pipes[1];
            p_inputs.copy_from_slice(&built_pipes[2..6]);
            colour_stage.pipeline = built_pipes[6];
            yuv_stage.pipeline = built_pipes[7];
            if let Some(s) = yuv_head0_slot {
                yuv_head0_stage.pipeline = built_pipes[s];
            }
            let next_after_head0 = if yuv_head0_slot.is_some() { 9 } else { 8 };
            feat_stage.pipeline = built_pipes[next_after_head0];
            if let Some(s) = feat_cnn3_slot {
                feat_cnn3_stage.pipeline = built_pipes[s];
            }
            let next_after_cnn3 = next_after_head0 + 1 + usize::from(feat_cnn3_slot.is_some());
            flow_pack_stage.pipeline = built_pipes[next_after_cnn3];
            meta_pack_stage.pipeline = built_pipes[next_after_cnn3 + 1];

            Ok((
                [cs[0], cs[1]],
                si0,
                si13,
                sph,
                [spd0, spd1],
                yuv_sets,
                yuv_head0_sets,
                [fs[0], fs[1]],
                sets_feat_cnn3,
                flow_pack_sets,
                meta_pack_sets,
            ))
        })();

        let (
            sets_colour,
            sets_input0,
            sets_input13,
            sets_pack_half,
            sets_prev_down,
            yuv_sets,
            yuv_head0_sets,
            sets_pack_feat,
            sets_feat_cnn3,
            flow_pack_sets,
            meta_pack_sets,
        ) = match init_res {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    for p in p_inputs.into_iter().chain([p_prev_down]) {
                        if p != vk::Pipeline::null() {
                            d.destroy_pipeline(p, None);
                        }
                    }
                    d.destroy_sampler(lin_sampler, None);
                }
                std_stage.destroy(d);
                in_stage.destroy(d);
                colour_stage.destroy(d);
                yuv_stage.destroy(d);
                yuv_head0_stage.destroy(d);
                feat_stage.destroy(d);
                feat_cnn3_stage.destroy(d);
                flow_pack_stage.destroy(d);
                meta_pack_stage.destroy(d);
                return Err(e);
            }
        };

        Ok(Self {
            owner,
            head,
            head_wt: head_wt_guard.bufs.remove(0),
            blocks,
            buffers: std::mem::take(&mut aux.bufs),
            lazy_debug: lazy_ctx,
            images: std::mem::take(&mut owned_imgs.items),
            lin_sampler,
            std_stage,
            p_inputs,
            p_prev_down,
            sets_pack_half,
            sets_prev_down,
            in_stage,
            sets_input0,
            sets_input13,
            colour_stage,
            sets_colour,
            yuv_stage,
            yuv_sets,
            yuv_head0_stage,
            yuv_head0_sets,
            head0_push: head0_meta.map(|(_, p4)| p4),
            unfused_head,
            yuv_next: [0; 2],
            feat_stage,
            sets_pack_feat,
            feat_cnn3_stage,
            sets_feat_cnn3,
            flow_pack_stage,
            flow_pack_sets,
            meta_pack_stage,
            meta_pack_sets,
            img_pack_next: 0,
            size,
            internal: [iw, ih],
            padded: [pw, ph],
            cam_scale,
            precision,
            allocated: used,
            slots: [None, None],
            last_pair_b: None,
            last_cam: None,
            has_prev: false,
            prev_slot: 0,
            imgs_ready: false,
        })
    }

    pub fn allocated_bytes(&self) -> u64 {
        self.allocated
    }

    pub fn cam_scale(&self) -> u32 {
        self.cam_scale
    }

    pub fn flow_extent(&self) -> [u32; 2] {
        [self.internal[0].div_ceil(2), self.internal[1].div_ceil(2)]
    }

    pub fn meta_extent(&self) -> [u32; 2] {
        self.internal
    }

    pub fn precision(&self) -> Precision {
        self.precision
    }

    #[doc(hidden)]
    pub fn set_unfused_head(&mut self, unfused: bool) -> Result<()> {
        if unfused {
            self.ensure_debug_bufs()?;
        }
        self.unfused_head = unfused;
        Ok(())
    }

    fn ensure_debug_bufs(&mut self) -> Result<()> {
        let Some(ctx) = self.lazy_debug.as_ref() else {
            return Ok(());
        };
        let d = self.owner.device();
        let limits = self.owner.limits();
        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        let mut owned = OwnedBufs::new(self.owner.clone());
        let mut extra_used = 0u64;
        for &bytes in &ctx.sizes {
            let buf = create_buffer(d, bytes)?;
            owned.bufs.push((buf, vk::DeviceMemory::null()));
            let req = unsafe { d.get_buffer_memory_requirements(buf) };
            if req.size > u64::from(limits.max_storage_buffer_range) {
                return Err(inv("camflow debug buffer exceeds max_storage_buffer_range"));
            }
            extra_used = extra_used.saturating_add(req.size);
        }
        if self.allocated.saturating_add(extra_used) > ctx.budget {
            return Err(Error::TooLarge {
                needed: self.allocated.saturating_add(extra_used),
                budget: ctx.budget,
            });
        }
        for pair in &mut owned.bufs {
            pair.1 = allocate_for(&*self.owner, pair.0, &local)?;
        }
        let head_prep = Plan::prepare(
            &*self.owner,
            &ctx.head_model,
            self.padded,
            self.precision,
            ctx.budget,
            true,
        )?;
        let tmp_rgb_buf = owned.bufs[0].0;
        let tmp_feat_buf = owned.bufs[1].0;
        let half_flow_buf = owned.bufs[2].0;
        let half_m_buf = owned.bufs[3].0;
        let half_r_buf = owned.bufs[4].0;
        let src_buf = owned.bufs[5].0;
        let mut head_bindings =
            vec![[vk::Buffer::null(); 2]; head_prep.layout.buffer_bytes.len() + 1];
        head_bindings[head_prep.weights] = [self.head_wt.0, self.head_wt.0];
        head_bindings[ctx.head_in_idx] = [tmp_rgb_buf, tmp_rgb_buf];
        head_bindings[ctx.head_out_idx] = [tmp_feat_buf, tmp_feat_buf];
        for (slot, &(idx, _)) in ctx.head_scratch.iter().enumerate() {
            let b = ctx.scratch.buffer(slot);
            head_bindings[idx] = [b, b];
        }
        let head = Plan::finalize(
            self.owner.clone(),
            ctx.bank.clone(),
            Some(ctx.scratch.clone()),
            head_prep,
            head_bindings,
            Vec::new(),
            0,
        )?;
        let mut new_bufs = std::mem::take(&mut owned.bufs);
        let write_bufs = |set: vk::DescriptorSet, pairs: &[(u32, vk::Buffer)]| {
            let infos: Vec<_> = pairs
                .iter()
                .map(|&(_, buf)| {
                    vk::DescriptorBufferInfo::default()
                        .buffer(buf)
                        .range(vk::WHOLE_SIZE)
                })
                .collect();
            let writes: Vec<_> = pairs
                .iter()
                .zip(&infos)
                .map(|(&(binding, _), info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(binding)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(std::slice::from_ref(info))
                })
                .collect();
            unsafe { d.update_descriptor_sets(&writes, &[]) };
        };
        write_bufs(
            self.sets_pack_half,
            &[(8, half_m_buf), (9, half_r_buf), (10, half_flow_buf)],
        );
        for k in 0..2 {
            write_bufs(self.sets_colour[k], &[(0, src_buf), (1, tmp_rgb_buf)]);
            write_bufs(self.sets_pack_feat[k], &[(0, tmp_feat_buf)]);
            for &s in &self.yuv_sets[k] {
                write_bufs(s, &[(2, tmp_rgb_buf)]);
            }
        }
        for (idx, pair) in LAZY_DEBUG_INDICES.into_iter().zip(new_bufs.drain(..)) {
            self.buffers[idx] = pair;
        }
        self.allocated = self.allocated.saturating_add(extra_used);
        self.head = head;
        self.lazy_debug = None;
        Ok(())
    }

    pub fn generic_steps(&self) -> usize {
        self.head.generic_steps() + self.blocks.iter().map(Plan::generic_steps).sum::<usize>()
    }

    /// Clear both endpoint caches and temporal `prev_flow` (e.g., on seek).
    pub fn reset(&mut self) {
        self.slots = [None, None];
        self.last_pair_b = None;
        self.last_cam = None;
        self.has_prev = false;
    }

    /// Invalidate only temporal `prev_flow` across a detected scene cut while keeping endpoints cached.
    pub fn reset_prev(&mut self) {
        self.has_prev = false;
        self.last_pair_b = None;
        self.last_cam = None;
    }

    fn make_push(
        &self,
        has_prev: bool,
        crop: [u32; 2],
        ten: bool,
        matrix: ColorMatrix,
        full_range: bool,
    ) -> [u8; PUSH_BYTES] {
        let (scale, unit) = if ten {
            (65535f32, 65280f32)
        } else {
            (255f32, 255f32)
        };
        let words: [u32; 16] = [
            self.internal[0],
            self.internal[1],
            self.padded[0],
            self.padded[1],
            0,
            u32::from(has_prev),
            matrix as u32,
            u32::from(full_range),
            crop[0],
            crop[1],
            scale.to_bits(),
            unit.to_bits(),
            self.cam_scale,
            self.size[0],
            self.size[1],
            0,
        ];
        let mut out = [0u8; PUSH_BYTES];
        for (i, &w) in words.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    fn ensure_imgs_ready(&mut self, cb: vk::CommandBuffer) {
        if self.imgs_ready {
            return;
        }
        let d = self.owner.device();
        let sub = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            level_count: 1,
            layer_count: 1,
            ..Default::default()
        };
        let bars: Vec<_> = self
            .images
            .iter()
            .map(|&(image, _, _)| {
                vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::SHADER_READ)
                    .image(image)
                    .subresource_range(sub)
            })
            .collect();
        unsafe {
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &bars,
            );
        }
        self.imgs_ready = true;
    }

    fn dispatch_feat_cnn3(&self, cb: vk::CommandBuffer, slot: usize, push: &[u8; PUSH_BYTES]) {
        let d = self.owner.device();
        let [pw, ph] = self.padded;
        unsafe {
            barrier_compute(d, cb);
            d.cmd_bind_pipeline(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.feat_cnn3_stage.pipeline,
            );
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.feat_cnn3_stage.layout,
                0,
                &[self.sets_feat_cnn3[slot]],
                &[],
            );
            d.cmd_push_constants(
                cb,
                self.feat_cnn3_stage.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                push,
            );
            d.cmd_dispatch(cb, (pw / 2 + 1).div_ceil(16), (ph / 2 + 1).div_ceil(8), 1);
        }
    }

    fn dispatch_pack_feat(&self, cb: vk::CommandBuffer, slot: usize, push: &[u8; PUSH_BYTES]) {
        let d = self.owner.device();
        let [pw, ph] = self.padded;
        unsafe {
            barrier_compute(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.feat_stage.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.feat_stage.layout,
                0,
                &[self.sets_pack_feat[slot]],
                &[],
            );
            d.cmd_push_constants(
                cb,
                self.feat_stage.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                push,
            );
            d.cmd_dispatch(cb, pw.div_ceil(16), ph.div_ceil(16), 1);
        }
    }

    fn record_head_range(&mut self, cb: vk::CommandBuffer, start: usize, end: usize) -> Result<()> {
        if start < end {
            barrier_compute(self.owner.device(), cb);
        }
        self.head.set_slot(0);
        unsafe { self.head.record_inner(cb, start..end, None, false, false) }
    }

    fn resolve_slots(&self, a_id: u64, b_id: u64) -> (usize, bool, usize, bool) {
        match (
            self.slots.iter().position(|&s| s == Some(a_id)),
            self.slots.iter().position(|&s| s == Some(b_id)),
        ) {
            (Some(sa), Some(sb)) => (sa, false, sb, false),
            (Some(sa), None) => (sa, false, 1 - sa, true),
            (None, Some(sb)) => (1 - sb, true, sb, false),
            (None, None) => (0, true, 1, true),
        }
    }

    unsafe fn record_blocks_core(
        &mut self,
        cb: vk::CommandBuffer,
        ab_order: usize,
        use_prev: bool,
        prev_in_slot: usize,
        push: &[u8; PUSH_BYTES],
        mut ts: Option<(vk::QueryPool, u32)>,
    ) -> Result<()> {
        let d = self.owner.device().clone();
        let [pw, ph] = self.padded;
        let g = |a: u32, b: u32| [a.div_ceil(8), b.div_ceil(8), 1];

        let mut p_in = *push;
        p_in[20..24].copy_from_slice(&u32::from(use_prev).to_le_bytes());

        for (i, &s) in SCALES.iter().enumerate() {
            unsafe {
                barrier_compute(&d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_inputs[i]);
                let set = if i == 0 {
                    self.sets_input0[ab_order][prev_in_slot]
                } else {
                    self.sets_input13[i - 1][ab_order]
                };
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.in_stage.layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.in_stage.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &p_in,
                );
                let [gx, gy, gz] = g(pw / s, ph / s);
                d.cmd_dispatch(cb, gx, gy, gz);
                if let Some((pool, ref mut q_idx)) = ts {
                    d.cmd_write_timestamp(cb, vk::PipelineStageFlags::COMPUTE_SHADER, pool, *q_idx);
                    *q_idx += 1;
                }
                barrier_compute(&d, cb);
            }
            let n = self.blocks[i].steps();
            unsafe { self.blocks[i].record_inner(cb, 0..n, None, false, false)? };
            if let Some((pool, ref mut q_idx)) = ts {
                unsafe {
                    d.cmd_write_timestamp(cb, vk::PipelineStageFlags::COMPUTE_SHADER, pool, *q_idx);
                }
                *q_idx += 1;
            }
        }
        Ok(())
    }

    unsafe fn record_yuv_inner(
        &mut self,
        cb: vk::CommandBuffer,
        a: &CamFrameIn,
        b: &CamFrameIn,
        cut_prev: bool,
        out: CamOutput,
        ts: Option<vk::QueryPool>,
    ) -> Result<()> {
        frame_in_crop(self.size, a.extent, a.crop)?;
        frame_in_crop(self.size, b.extent, b.crop)?;
        let (sa, need_a, sb, need_b) = self.resolve_slots(a.id, b.id);
        let d = self.owner.device().clone();
        let [pw, ph] = self.padded;

        let old_slots = self.slots;
        let old_last_b = self.last_pair_b;
        let old_last_cam = self.last_cam;
        let old_has_prev = self.has_prev;
        let old_prev_slot = self.prev_slot;
        let old_imgs_ready = self.imgs_ready;

        let res: Result<()> = (|| {
            self.ensure_imgs_ready(cb);
            barrier(&d, cb);
            let mut need_barrier_before_yuv = false;
            for (need, slot, frame) in [(need_a, sa, a), (need_b, sb, b)] {
                if !need {
                    continue;
                }
                if need_barrier_before_yuv {
                    barrier_compute(&d, cb);
                }
                need_barrier_before_yuv = true;
                let use_fused_head0 = !self.unfused_head && self.head0_push.is_some();
                let next_idx = self.yuv_next[slot];
                self.yuv_next[slot] = (next_idx + 1) % FRAME_IN_SETS;
                let set = if use_fused_head0 {
                    self.yuv_head0_sets[slot][next_idx]
                } else {
                    self.yuv_sets[slot][next_idx]
                };
                let infos = [frame.luma, frame.chroma].map(|v| {
                    [vk::DescriptorImageInfo::default()
                        .image_view(v)
                        .image_layout(frame.layout)]
                });
                let writes: Vec<_> = infos
                    .iter()
                    .enumerate()
                    .map(|(idx, inf)| {
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(idx as u32)
                            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                            .image_info(inf)
                    })
                    .collect();
                let push =
                    self.make_push(false, frame.crop, frame.ten, frame.matrix, frame.full_range);
                unsafe {
                    d.update_descriptor_sets(&writes, &[]);
                    if let (true, Some(h0)) = (use_fused_head0, self.head0_push) {
                        let mut push80 = [0u8; PUSH_BYTES + 16];
                        push80[..PUSH_BYTES].copy_from_slice(&push);
                        for (i, &w) in h0.iter().enumerate() {
                            push80[PUSH_BYTES + 4 * i..PUSH_BYTES + 4 * i + 4]
                                .copy_from_slice(&w.to_le_bytes());
                        }
                        d.cmd_bind_pipeline(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.yuv_head0_stage.pipeline,
                        );
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.yuv_head0_stage.layout,
                            0,
                            &[set],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            self.yuv_head0_stage.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &push80,
                        );
                        d.cmd_dispatch(cb, (pw / 2).div_ceil(16), (ph / 2).div_ceil(8), 1);
                    } else {
                        d.cmd_bind_pipeline(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.yuv_stage.pipeline,
                        );
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.yuv_stage.layout,
                            0,
                            &[set],
                            &[],
                        );
                        d.cmd_push_constants(
                            cb,
                            self.yuv_stage.layout,
                            vk::ShaderStageFlags::COMPUTE,
                            0,
                            &push,
                        );
                        d.cmd_dispatch(cb, pw.div_ceil(16), ph.div_ceil(16), 1);
                    }
                    if let Some(pool) = ts {
                        d.cmd_write_timestamp(cb, vk::PipelineStageFlags::COMPUTE_SHADER, pool, 1);
                    }
                }
                let use_fused_cnn3 =
                    !self.unfused_head && self.feat_cnn3_stage.pipeline != vk::Pipeline::null();
                let head_end = if use_fused_cnn3 {
                    self.head.steps() - 1
                } else {
                    self.head.steps()
                };
                self.record_head_range(cb, usize::from(use_fused_head0), head_end)?;
                if let Some(pool) = ts {
                    unsafe {
                        d.cmd_write_timestamp(cb, vk::PipelineStageFlags::COMPUTE_SHADER, pool, 2);
                    }
                }
                if use_fused_cnn3 {
                    self.dispatch_feat_cnn3(cb, slot, &push);
                } else {
                    self.dispatch_pack_feat(cb, slot, &push);
                }
                if let Some(pool) = ts {
                    unsafe {
                        d.cmd_write_timestamp(cb, vk::PipelineStageFlags::COMPUTE_SHADER, pool, 3);
                    }
                }
            }

            let ab_order = usize::from(sa != 0);
            let inv_cs = 1.0 / (self.cam_scale as f32);
            let cam_internal = out
                .global_cam
                .filter(|g| g[0].is_finite() && g[1].is_finite())
                .map(|[gx, gy]| [gx * inv_cs, gy * inv_cs]);
            let cam_jumped = match (self.last_cam, cam_internal) {
                (Some([lx, ly]), Some([cx, cy])) => (cx - lx).hypot(cy - ly) > 4.5,
                _ => false,
            };
            let use_prev = !cut_prev
                && !cam_jumped
                && self.has_prev
                && self.last_pair_b == Some(a.id)
                && a.id != b.id;
            let next_prev_slot = self.prev_slot ^ 1;
            let mut push = self.make_push(use_prev, a.crop, a.ten, a.matrix, a.full_range);
            if let Some([cx, cy]) = cam_internal {
                push[40..44].copy_from_slice(&cx.to_bits().to_le_bytes());
                push[44..48].copy_from_slice(&cy.to_bits().to_le_bytes());
                push[60..64].copy_from_slice(&1u32.to_le_bytes());
            }
            unsafe {
                self.record_blocks_core(
                    cb,
                    ab_order,
                    use_prev,
                    self.prev_slot,
                    &push,
                    ts.map(|pool| (pool, 4)),
                )?;
            }

            let pack_idx = self.img_pack_next;
            self.img_pack_next = (self.img_pack_next + 1) % self.flow_pack_sets.len();
            let flow_set = self.flow_pack_sets[pack_idx][ab_order];
            let meta_set = self.meta_pack_sets[pack_idx][ab_order];
            let flow_inf = [vk::DescriptorImageInfo::default()
                .image_view(out.flow_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let meta_inf = [vk::DescriptorImageInfo::default()
                .image_view(out.meta_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(flow_set)
                    .dst_binding(8)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&flow_inf),
                vk::WriteDescriptorSet::default()
                    .dst_set(meta_set)
                    .dst_binding(9)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&meta_inf),
            ];
            let flow_w = self.internal[0].div_ceil(2);
            let flow_h = self.internal[1].div_ceil(2);
            unsafe {
                d.update_descriptor_sets(&writes, &[]);
                barrier_compute(&d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_prev_down);
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.std_stage.layout,
                    0,
                    &[self.sets_prev_down[next_prev_slot]],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.std_stage.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &push,
                );
                d.cmd_dispatch(cb, (pw / 16).div_ceil(8), (ph / 16).div_ceil(8), 1);

                d.cmd_bind_pipeline(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.flow_pack_stage.pipeline,
                );
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.flow_pack_stage.layout,
                    0,
                    &[flow_set],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.flow_pack_stage.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &push,
                );
                d.cmd_dispatch(cb, flow_w.div_ceil(8), flow_h.div_ceil(8), 1);

                barrier_compute(&d, cb);

                d.cmd_bind_pipeline(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.meta_pack_stage.pipeline,
                );
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.meta_pack_stage.layout,
                    0,
                    &[meta_set],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.meta_pack_stage.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &push,
                );
                d.cmd_dispatch(
                    cb,
                    self.internal[0].div_ceil(32),
                    self.internal[1].div_ceil(16),
                    1,
                );
                barrier(&d, cb);
            }
            self.slots[sa] = Some(a.id);
            self.slots[sb] = Some(b.id);
            self.last_pair_b = Some(b.id);
            self.last_cam = cam_internal;
            self.has_prev = true;
            self.prev_slot = next_prev_slot;
            Ok(())
        })();

        if res.is_err() {
            self.slots = old_slots;
            self.last_pair_b = old_last_b;
            self.last_cam = old_last_cam;
            self.has_prev = old_has_prev;
            self.prev_slot = old_prev_slot;
            self.imgs_ready = old_imgs_ready;
        }
        res
    }

    /// Record CamFlow inference on two decoded Y'CbCr frames (`a`, `b`), populating `out.flow_view`
    /// (`rgba16f` in full-frame source pixel units) and `out.meta_view` (`rgba8unorm`).
    /// Caller ensures `out` images are in `VK_IMAGE_LAYOUT_GENERAL` with `SHADER_STORAGE_WRITE`.
    ///
    /// # Safety
    /// Command buffer `cb` must be in recording state on an active queue matching `owner`, and
    /// caller handles external barriers before/after `cb` completes.
    pub unsafe fn record_yuv(
        &mut self,
        cb: vk::CommandBuffer,
        a: &CamFrameIn,
        b: &CamFrameIn,
        cut_prev: bool,
        out: CamOutput,
    ) -> Result<()> {
        unsafe { self.record_yuv_inner(cb, a, b, cut_prev, out, None) }
    }

    /// Reference-parity entrypoint used by `rpv-nn-check camflow-equal`: executes on `(3, H, W)` YCbCr444
    /// float vectors + optional `prev_flow_s16` `(4, ph/16, pw/16)` NCHW tensor, returning unpacked `(flow_half, m_logit, r_logit)`.
    pub fn run_ycc_bufs(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        ycc0: &[f32],
        ycc1: &[f32],
        prev_flow_nchw: Option<&[f32]>,
    ) -> Result<CamDebugOutputs> {
        self.ensure_debug_bufs()?;
        let [w, h] = self.size;
        let [pw, ph] = self.padded;
        let expected_in = 3 * w as usize * h as usize;
        if ycc0.len() != expected_in || ycc1.len() != expected_in {
            return Err(inv("camflow run_ycc_bufs: unexpected input size"));
        }
        let gw16 = (pw / 16) as usize;
        let gh16 = (ph / 16) as usize;
        let has_prev = prev_flow_nchw.is_some();
        if let Some(pf) = prev_flow_nchw {
            if pf.len() != 4 * gw16 * gh16 {
                return Err(inv("camflow run_ycc_bufs: unexpected prev_flow size"));
            }
            let packed_pf = pack::pack_quads(pf, [4, gh16 as u32, gw16 as u32]);
            let pb: &[u8] = unsafe {
                std::slice::from_raw_parts(packed_pf.as_ptr().cast::<u8>(), packed_pf.len() * 4)
            };
            upload(&*self.owner, queue, queue_family, self.buffers[PREV].0, pb)?;
        }

        let push = self.make_push(has_prev, [0, 0], false, ColorMatrix::Bt709, false);
        let d = self.owner.device().clone();

        for (slot, ycc) in [(0usize, ycc0), (1usize, ycc1)] {
            let quads = pack::pack_quads(ycc, [3, h, w]);
            let qb: &[u8] =
                unsafe { std::slice::from_raw_parts(quads.as_ptr().cast::<u8>(), quads.len() * 4) };
            let owner = self.owner.clone();
            upload(&*owner, queue, queue_family, self.buffers[SRC_BUF].0, qb)?;
            crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| {
                self.ensure_imgs_ready(cb);
                unsafe {
                    barrier(&d, cb);
                    d.cmd_bind_pipeline(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        self.colour_stage.pipeline,
                    );
                    d.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        self.colour_stage.layout,
                        0,
                        &[self.sets_colour[slot]],
                        &[],
                    );
                    d.cmd_push_constants(
                        cb,
                        self.colour_stage.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        &push,
                    );
                    d.cmd_dispatch(cb, pw.div_ceil(16), ph.div_ceil(16), 1);
                }
                self.record_head_range(cb, 0, self.head.steps())?;
                self.dispatch_pack_feat(cb, slot, &push);
                barrier(&d, cb);
                Ok(())
            })?;
        }

        let owner = self.owner.clone();
        crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| {
            unsafe {
                barrier(&d, cb);
                self.record_blocks_core(cb, 0, has_prev, 0, &push, None)?;
                barrier_compute(&d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.std_stage.pipeline);
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.std_stage.layout,
                    0,
                    &[self.sets_pack_half],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.std_stage.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &push,
                );
                d.cmd_dispatch(cb, (pw / 2).div_ceil(8), (ph / 2).div_ceil(8), 1);
                barrier(&d, cb);
            }
            Ok(())
        })?;

        let (hw, hh) = (pw / 2, ph / 2);
        let half_n = (hw * hh) as usize;
        let fl_bytes = download(
            &*self.owner,
            queue,
            queue_family,
            self.buffers[HALF_FLOW].0,
            half_n as u64 * 16,
        )?;
        let m_bytes = download(
            &*self.owner,
            queue,
            queue_family,
            self.buffers[HALF_M].0,
            half_n as u64 * 4,
        )?;
        let r_bytes = download(
            &*self.owner,
            queue,
            queue_family,
            self.buffers[HALF_R].0,
            half_n as u64 * 4,
        )?;
        let fl_quads: Vec<f32> = fl_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        let flow_half = pack::unpack_quads(&fl_quads, [4, hh, hw]);
        let m_logit = m_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        let r_logit = r_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        Ok(CamDebugOutputs {
            flow_half,
            m_logit,
            r_logit,
            hw,
            hh,
            generic_steps: self.generic_steps(),
            precision: self.precision,
        })
    }

    /// Detailed hot steady-state benchmark (`>= 450 ms` clock warmup, 200 measured runs,
    /// per-stage GPU timestamps, and cold 2 s-idle timing).
    pub fn measure_pair_breakdown(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
    ) -> Result<CamTimingReport> {
        if valid_bits == 0 || runs == 0 {
            return Err(inv("no timestamps to measure CamFlow with"));
        }
        let [iw, ih] = self.internal;
        let [fw, fh] = self.flow_extent();
        let owner = self.owner.clone();
        let yuv = super::rife::TempYuvPlanes::new(&owner, queue, queue_family, self.size)?;
        let flow_res = TempStorageImage::new(
            owner.clone(),
            queue,
            queue_family,
            vk::Format::R16G16B16A16_SFLOAT,
            [fw, fh],
        )?;
        let meta_res = TempStorageImage::new(
            owner.clone(),
            queue,
            queue_family,
            vk::Format::R8G8B8A8_UNORM,
            [iw, ih],
        )?;
        let out = CamOutput {
            flow_view: flow_res.view,
            meta_view: meta_res.view,
            global_cam: Some([8.0, -2.0]),
        };
        let frame0 = CamFrameIn {
            id: 1,
            luma: yuv.views[0],
            chroma: yuv.views[1],
            extent: self.size,
            layout: vk::ImageLayout::GENERAL,
            ten: false,
            crop: [0, 0],
            matrix: ColorMatrix::Bt709,
            full_range: false,
        };
        let frame1 = CamFrameIn { id: 2, ..frame0 };

        // Cold initial shot to initialize image layouts & populate slots = [1, 2].
        crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| unsafe {
            self.record_yuv(cb, &frame0, &frame1, true, out)
        })?;

        let d = owner.device().clone();
        let mask = if valid_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << valid_bits) - 1
        };
        let ms_per_tick = f64::from(owner.limits().timestamp_period) / 1e6;
        let step_names: [&'static str; 12] = [
            "colour_yuv",
            "head",
            "pack_feat",
            "input0",
            "block0",
            "input1",
            "block1",
            "input2",
            "block2",
            "input3",
            "block3",
            "prev_down+pack_img",
        ];

        unsafe {
            let queries = d.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(13),
                None,
            )?;
            let pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family),
                None,
            );
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None);

            let res: Result<CamTimingReport> = (|| {
                let (pool, fence) = (pool?, fence?);
                let cmds = d.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(2),
                )?;
                let (cb_total, cb_steps) = (cmds[0], cmds[1]);

                let fa = CamFrameIn { id: 2, ..frame0 };
                let fb = CamFrameIn { id: 3, ..frame0 };

                d.begin_command_buffer(cb_total, &vk::CommandBufferBeginInfo::default())?;
                d.cmd_reset_query_pool(cb_total, queries, 0, 2);
                d.cmd_write_timestamp(cb_total, vk::PipelineStageFlags::TOP_OF_PIPE, queries, 0);
                self.record_yuv_inner(cb_total, &fa, &fb, false, out, None)?;
                d.cmd_write_timestamp(cb_total, vk::PipelineStageFlags::BOTTOM_OF_PIPE, queries, 1);
                d.end_command_buffer(cb_total)?;

                // Reset slots back to [1, 2] so cb_steps records the same 1-cached-frame incremental pair.
                self.slots = [Some(1), Some(2)];
                self.last_pair_b = Some(2);
                self.prev_slot = 1;
                d.begin_command_buffer(cb_steps, &vk::CommandBufferBeginInfo::default())?;
                d.cmd_reset_query_pool(cb_steps, queries, 0, 13);
                d.cmd_write_timestamp(cb_steps, vk::PipelineStageFlags::TOP_OF_PIPE, queries, 0);
                self.record_yuv_inner(cb_steps, &fa, &fb, false, out, Some(queries))?;
                d.cmd_write_timestamp(
                    cb_steps,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    queries,
                    12,
                );
                d.end_command_buffer(cb_steps)?;

                // Warmup >= 450 ms + warmup iterations so GPU exits P8 idle clock state.
                let warm_deadline = Instant::now() + Duration::from_millis(450);
                let mut w = 0usize;
                while w < warmup || Instant::now() < warm_deadline {
                    crate::exec::submit(
                        &*owner,
                        queue,
                        &[vk::SubmitInfo::default().command_buffers(&[cb_total])],
                        fence,
                    )?;
                    d.wait_for_fences(&[fence], true, u64::MAX)?;
                    d.reset_fences(&[fence])?;
                    w += 1;
                }

                // Measure total incremental pair latency without internal timestamps.
                let mut tot_samples = Vec::with_capacity(runs);
                let mut t2 = [0u64; 2];
                for _ in 0..runs {
                    crate::exec::submit(
                        &*owner,
                        queue,
                        &[vk::SubmitInfo::default().command_buffers(&[cb_total])],
                        fence,
                    )?;
                    d.wait_for_fences(&[fence], true, u64::MAX)?;
                    d.reset_fences(&[fence])?;
                    d.get_query_pool_results(
                        queries,
                        0,
                        &mut t2,
                        vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                    )?;
                    tot_samples.push((t2[1].wrapping_sub(t2[0]) & mask) as f64 * ms_per_tick);
                }
                tot_samples.sort_by(f64::total_cmp);
                let hot_median_ms = tot_samples[tot_samples.len() / 2];

                // Measure per-stage timestamps (50 runs).
                let stage_runs = runs.min(50);
                let mut stage_samples: Vec<Vec<f64>> =
                    (0..12).map(|_| Vec::with_capacity(stage_runs)).collect();
                let mut t13 = [0u64; 13];
                for _ in 0..stage_runs {
                    crate::exec::submit(
                        &*owner,
                        queue,
                        &[vk::SubmitInfo::default().command_buffers(&[cb_steps])],
                        fence,
                    )?;
                    d.wait_for_fences(&[fence], true, u64::MAX)?;
                    d.reset_fences(&[fence])?;
                    d.get_query_pool_results(
                        queries,
                        0,
                        &mut t13,
                        vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                    )?;
                    for (idx, w2) in t13.windows(2).enumerate() {
                        stage_samples[idx]
                            .push((w2[1].wrapping_sub(w2[0]) & mask) as f64 * ms_per_tick);
                    }
                }
                let stages: Vec<(&'static str, f64)> = step_names
                    .iter()
                    .zip(stage_samples)
                    .map(|(&name, mut v)| {
                        v.sort_by(f64::total_cmp);
                        (name, v[v.len() / 2])
                    })
                    .collect();

                // Cold single-shot timing after 2 s idle (matches rpv-nn-check time --idle).
                std::thread::sleep(Duration::from_secs(2));
                crate::exec::submit(
                    &*owner,
                    queue,
                    &[vk::SubmitInfo::default().command_buffers(&[cb_total])],
                    fence,
                )?;
                d.wait_for_fences(&[fence], true, u64::MAX)?;
                d.reset_fences(&[fence])?;
                d.get_query_pool_results(
                    queries,
                    0,
                    &mut t2,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )?;
                let after_idle_ms = (t2[1].wrapping_sub(t2[0]) & mask) as f64 * ms_per_tick;

                Ok(CamTimingReport {
                    hot_median_ms,
                    after_idle_ms,
                    stages,
                })
            })();

            if let Ok(fence) = fence {
                d.destroy_fence(fence, None);
            }
            if let Ok(pool) = pool {
                d.destroy_command_pool(pool, None);
            }
            d.destroy_query_pool(queries, None);
            drop(meta_res);
            drop(flow_res);
            res
        }
    }

    /// Hot incremental pair GPU timing benchmark (`camflow-time`): returns `[hot_median_ms]`.
    pub fn measure_pair_ms(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
    ) -> Result<Vec<f64>> {
        let rep = self.measure_pair_breakdown(queue, queue_family, valid_bits, warmup, runs)?;
        Ok(vec![rep.hot_median_ms])
    }
}

struct TempStorageImage {
    owner: Arc<dyn DeviceOwner>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl Drop for TempStorageImage {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            if self.view != vk::ImageView::null() {
                d.destroy_image_view(self.view, None);
            }
            if self.image != vk::Image::null() {
                d.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                d.free_memory(self.memory, None);
            }
        }
    }
}

impl TempStorageImage {
    fn new(
        owner: Arc<dyn DeviceOwner>,
        queue: vk::Queue,
        queue_family: u32,
        format: vk::Format,
        [w, h]: [u32; 2],
    ) -> Result<Self> {
        let d = owner.device().clone();
        let image = unsafe {
            d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?
        };
        let mut guard = Self {
            owner,
            image,
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        };
        let req = unsafe { d.get_image_memory_requirements(guard.image) };
        let mem_props = guard.owner.memory();
        let mem_ty = (0..mem_props.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && mem_props.memory_types[i as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or_else(|| inv("camflow: no device-local image memory"))?;
        guard.memory = unsafe {
            d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mem_ty),
                None,
            )?
        };
        unsafe { d.bind_image_memory(guard.image, guard.memory, 0)? };
        guard.view = unsafe {
            d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(guard.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        level_count: 1,
                        layer_count: 1,
                        ..Default::default()
                    }),
                None,
            )?
        };
        crate::exec::one_shot(&*guard.owner, queue, queue_family, &mut |cb| {
            unsafe {
                d.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(
                            vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::SHADER_READ,
                        )
                        .image(guard.image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            level_count: 1,
                            layer_count: 1,
                            ..Default::default()
                        })],
                );
            }
            Ok(())
        })?;
        Ok(guard)
    }
}

impl Drop for CamFlow {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &(buf, mem) in self.buffers.iter().chain(std::iter::once(&self.head_wt)) {
                if buf != vk::Buffer::null() {
                    d.destroy_buffer(buf, None);
                }
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
            for &(img, mem, view) in &self.images {
                if view != vk::ImageView::null() {
                    d.destroy_image_view(view, None);
                }
                if img != vk::Image::null() {
                    d.destroy_image(img, None);
                }
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
            if self.lin_sampler != vk::Sampler::null() {
                d.destroy_sampler(self.lin_sampler, None);
            }
            for p in self.p_inputs.into_iter().chain([self.p_prev_down]) {
                if p != vk::Pipeline::null() {
                    d.destroy_pipeline(p, None);
                }
            }
        }
        self.std_stage.destroy(d);
        self.in_stage.destroy(d);
        self.colour_stage.destroy(d);
        self.yuv_stage.destroy(d);
        self.yuv_head0_stage.destroy(d);
        self.feat_stage.destroy(d);
        self.feat_cnn3_stage.destroy(d);
        self.flow_pack_stage.destroy(d);
        self.meta_pack_stage.destroy(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push(format!("rpv-camflow-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, b"{}").unwrap();
    }

    #[test]
    fn find_bundle_dir_for_respects_precedence_and_authoritative_env() {
        let root = TempRoot::new("precedence");
        let cam_dir = root.0.join("cam_dir");
        let cam_file = root.0.join("cam_file/camflow-v1.json");
        let models_empty = root.0.join("empty_models");
        let exe_path = root.0.join("prefix/bin/rpv");
        let exe_models = root.0.join("prefix/share/rpv/models");
        let local_app = root.0.join("localappdata");
        let home = root.0.join("home");
        let cwd = root.0.join("checkout");

        std::fs::create_dir_all(&cam_dir).unwrap();
        std::fs::create_dir_all(&models_empty).unwrap();
        touch(&cam_file);
        touch(&exe_models.join("camflow-v1.json"));
        touch(&local_app.join("rpv/models/camflow-v1.json"));
        touch(&home.join(".local/share/rpv/models/camflow-v1.json"));
        touch(&cwd.join("lab/nn/camflow/bundle/camflow-v1.json"));

        // 1. RPV_CAMFLOW_MODEL (dir, file, and invalid path without fallthrough)
        assert_eq!(
            find_bundle_dir_for(
                Some(cam_dir.as_os_str()),
                Some(models_empty.as_os_str()),
                Some(&exe_path),
                Some(home.as_os_str()),
                Some(local_app.as_os_str()),
                Some(&cwd),
            )
            .unwrap(),
            cam_dir
        );
        assert_eq!(
            find_bundle_dir_for(Some(cam_file.as_os_str()), None, None, None, None, None,).unwrap(),
            cam_file.parent().unwrap()
        );
        let missing_cam = root.0.join("does-not-exist");
        assert!(
            find_bundle_dir_for(
                Some(missing_cam.as_os_str()),
                None,
                Some(&exe_path),
                Some(home.as_os_str()),
                Some(local_app.as_os_str()),
                Some(&cwd),
            )
            .is_err()
        );

        // 2. RPV_MODELS_DIR is authoritative even when empty (no silent fallthrough)
        assert_eq!(
            find_bundle_dir_for(
                None,
                Some(models_empty.as_os_str()),
                Some(&exe_path),
                Some(home.as_os_str()),
                Some(local_app.as_os_str()),
                Some(&cwd),
            )
            .unwrap(),
            models_empty
        );

        // 3. <exe>/../../share/rpv/models > LOCALAPPDATA > HOME > cwd
        assert_eq!(
            find_bundle_dir_for(
                None,
                None,
                Some(&exe_path),
                Some(home.as_os_str()),
                Some(local_app.as_os_str()),
                Some(&cwd),
            )
            .unwrap(),
            exe_models
        );
        assert_eq!(
            find_bundle_dir_for(
                None,
                None,
                None,
                Some(home.as_os_str()),
                Some(local_app.as_os_str()),
                Some(&cwd),
            )
            .unwrap(),
            local_app.join("rpv/models")
        );
        assert_eq!(
            find_bundle_dir_for(None, None, None, Some(home.as_os_str()), None, Some(&cwd))
                .unwrap(),
            home.join(".local/share/rpv/models")
        );
        assert_eq!(
            find_bundle_dir_for(None, None, None, None, None, Some(&cwd)).unwrap(),
            cwd.join("lab/nn/camflow/bundle")
        );

        // 4. Missing everywhere returns Err
        assert!(
            find_bundle_dir_for(
                None,
                Some(OsStr::new("")),
                None,
                Some(OsStr::new("")),
                None,
                Some(&root.0),
            )
            .is_err()
        );
    }
}
