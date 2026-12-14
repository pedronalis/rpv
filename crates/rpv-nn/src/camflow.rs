//! The `CamFlow v1` runner (`camflow-v1.json`): 100% in-house bidirectional midpoint flow,
//! occlusion, cadence rigidity, and stationary thin-stroke detector on Vulkan (`INT8` Tensor Cores
//! with `Fp32` fallback, automatic `/2` scaling above 1080p, 2-slot frame-ID `RGB`/`Head` cache,
//! and temporal `prev_flow` warm-start).
use crate::{
    ColorMatrix, Error, Model, Plan, Precision, Result,
    camflow_wgsl::{self, SCALES},
    exec::{
        PipelineBank, ScratchPool, UploadBatch, allocate_for, barrier, barrier_compute,
        create_buffer, download, measure, upload,
    },
    frame::{FRAME_IN_SETS, frame_in_crop},
    inv, pack, sha256,
};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

static PASSES: [&[u8]; 13] = [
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
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-pack_img.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-camflow-colour_yuv.spv.z")),
];

static EMBEDDED_MANIFEST_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/camflow-v1.json.z"));
static EMBEDDED_HEAD_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cam_head.rpvnn.z"));
static EMBEDDED_BLOCKS_Z: [&[u8]; 4] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/cam_block0.rpvnn.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/cam_block1.rpvnn.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/cam_block2.rpvnn.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/cam_block3.rpvnn.z")),
];

const EMBEDDED_NAMES: [&str; 5] = [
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
/// RGB[0..2], FEAT[0..2], PRM[0..4], PREV[0..2], HALF_FLOW, HALF_M, HALF_R, SRC_BUF.
const RGB: usize = 0;
const FEAT: usize = 2;
const PRM: usize = 4;
const PREV: usize = 8;
const HALF_FLOW: usize = 10;
const HALF_M: usize = 11;
const HALF_R: usize = 12;
const SRC_BUF: usize = 13;

fn listed_manifest_hash() -> Option<[u8; 32]> {
    include_str!("../models.sha256")
        .lines()
        .find_map(|line| {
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

/// Source channel index convention emitted by `camflow_export.py`.
fn expected_src(i: usize, c: usize) -> usize {
    if i == 0 {
        c
    } else if c < 23 {
        c
    } else if c == 23 {
        3
    } else {
        c
    }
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
    let m: Value = serde_json::from_slice(bytes).map_err(|e| inv(format!("camflow manifest: {e}")))?;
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
                    || ch["src"].as_u64() != Some(expected_src(i, 4 * q + c) as u64)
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
    for (p, expected_name) in out.iter().zip(EMBEDDED_NAMES) {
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
                d.destroy_buffer(buf, None);
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
        }
    }
}

struct YuvIn {
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    sets: [[vk::DescriptorSet; FRAME_IN_SETS]; 2],
    next: [usize; 2],
}

impl YuvIn {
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
    }
}

struct ImgPack {
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    sets: Vec<[vk::DescriptorSet; 2]>,
    next: usize,
}

impl ImgPack {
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
    }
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

enum BundleSource {
    Embedded,
    Dir(PathBuf),
}

fn find_bundle_dir() -> BundleSource {
    if let Some(p) = std::env::var_os("RPV_CAMFLOW_MODEL").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_dir() {
            return BundleSource::Dir(p);
        }
        if let Some(dir) = p.parent()
            && p.is_file()
        {
            return BundleSource::Dir(dir.to_path_buf());
        }
    }
    if let Some(dir) = std::env::var_os("RPV_MODELS_DIR").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        if dir.join("camflow-v1.json").is_file() {
            return BundleSource::Dir(dir);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe
            .parent()
            .and_then(|b| b.parent())
            .map(|p| p.join("share/rpv/models"))
        && dir.join("camflow-v1.json").is_file()
    {
        return BundleSource::Dir(dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let dir = PathBuf::from(home).join(".local/share/rpv/models");
        if dir.join("camflow-v1.json").is_file() {
            return BundleSource::Dir(dir);
        }
    }
    BundleSource::Embedded
}

fn load_bundle_bytes(src: &BundleSource) -> Result<(Vec<u8>, [Vec<u8>; 5])> {
    match src {
        BundleSource::Embedded => {
            let man = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_MANIFEST_Z)
                .map_err(|_| inv("camflow embedded manifest corrupt"))?;
            let head = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_HEAD_Z)
                .map_err(|_| inv("camflow embedded head corrupt"))?;
            let b0 = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_BLOCKS_Z[0])
                .map_err(|_| inv("camflow embedded block0 corrupt"))?;
            let b1 = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_BLOCKS_Z[1])
                .map_err(|_| inv("camflow embedded block1 corrupt"))?;
            let b2 = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_BLOCKS_Z[2])
                .map_err(|_| inv("camflow embedded block2 corrupt"))?;
            let b3 = miniz_oxide::inflate::decompress_to_vec(EMBEDDED_BLOCKS_Z[3])
                .map_err(|_| inv("camflow embedded block3 corrupt"))?;
            Ok((man, [head, b0, b1, b2, b3]))
        }
        BundleSource::Dir(dir) => {
            let read_regular = |p: &Path| -> Result<Vec<u8>> {
                let m = std::fs::metadata(p).map_err(|e| inv(format!("{}: {e}", p.display())))?;
                if !m.is_file() || m.len() > MAX_FILE {
                    return Err(inv(format!("{}: invalid model file", p.display())));
                }
                std::fs::read(p).map_err(|e| inv(format!("{}: {e}", p.display())))
            };
            let man = read_regular(&dir.join("camflow-v1.json"))?;
            let mut blobs = Vec::with_capacity(5);
            for name in EMBEDDED_NAMES {
                blobs.push(read_regular(&dir.join(name))?);
            }
            Ok((man, blobs.try_into().unwrap()))
        }
    }
}

/// GPU runner for `CamFlow v1`.
pub struct CamFlow {
    owner: Arc<dyn DeviceOwner>,
    head: Plan,
    blocks: [Plan; 4],
    buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    p_colour: vk::Pipeline,
    p_inputs: [vk::Pipeline; 4],
    p_pack_half: vk::Pipeline,
    p_prev_down: vk::Pipeline,
    sets_colour: [vk::DescriptorSet; 2],
    sets_input0: [[vk::DescriptorSet; 2]; 2], // [ab_order][prev_slot]
    sets_input13: [[vk::DescriptorSet; 2]; 3],
    sets_pack_half: vk::DescriptorSet,
    sets_prev_down: [vk::DescriptorSet; 2], // [next_prev_slot]
    yuv_in: YuvIn,
    img_pack: ImgPack,
    size: [u32; 2],
    internal: [u32; 2],
    padded: [u32; 2],
    cam_scale: u32,
    precision: Precision,
    allocated: u64,
    slots: [Option<u64>; 2],
    last_pair_b: Option<u64>,
    has_prev: bool,
    prev_slot: usize,
}

impl CamFlow {
    /// Load default `CamFlow v1` bundle (on-disk verified manifest or embedded fallback) for source `size`.
    pub fn new(owner: Arc<dyn DeviceOwner>, size: [u32; 2], budget: u64) -> Result<Self> {
        let src = find_bundle_dir();
        let expected_sha = match &src {
            BundleSource::Embedded => listed_manifest_hash(),
            BundleSource::Dir(_) => listed_manifest_hash(),
        };
        Self::build(owner, &src, expected_sha.as_ref(), size, budget, None)
    }

    /// Load `CamFlow v1` from an explicit directory (and optional precision override) for testing/tools.
    pub fn from_dir(
        owner: Arc<dyn DeviceOwner>,
        dir: &Path,
        size: [u32; 2],
        budget: u64,
        precision: Option<Precision>,
    ) -> Result<Self> {
        Self::build(
            owner,
            &BundleSource::Dir(dir.to_path_buf()),
            None,
            size,
            budget,
            precision,
        )
    }

    fn build(
        owner: Arc<dyn DeviceOwner>,
        src: &BundleSource,
        expected_manifest_sha: Option<&[u8; 32]>,
        size: [u32; 2],
        budget: u64,
        precision_override: Option<Precision>,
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

        let (man_bytes, blobs) = load_bundle_bytes(src)?;
        let parts = parse_manifest(&man_bytes, expected_manifest_sha)?;
        let head_model = Model::parse(&blobs[0], &parts[0].sha256)?;
        let block_models = [
            Model::parse(&blobs[1], &parts[1].sha256)?,
            Model::parse(&blobs[2], &parts[2].sha256)?,
            Model::parse(&blobs[3], &parts[3].sha256)?,
            Model::parse(&blobs[4], &parts[4].sha256)?,
        ];

        let bank = Arc::new(PipelineBank::new(owner.clone())?);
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
            let prep = Plan::prepare(&*owner, model, [gw, gh], precision, budget, false)?;
            let cin = camflow_wgsl::kinds(i).len() as u32;
            let expected_in_bytes = if fp32 {
                u64::from(gw) * u64::from(gh) * u64::from(cin.div_ceil(4)) * 16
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
        let mut aux = OwnedBufs::new(owner.clone());
        let aux_sizes: [u64; 14] = [
            quads(pw, ph),
            quads(pw, ph),
            feat_bytes,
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
        ];
        for bytes in aux_sizes {
            create_checked(bytes, &mut aux, &mut used)?;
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
            RGB,
            RGB + 1,
            FEAT,
            FEAT + 1,
            PREV,
            PREV + 1,
            HALF_FLOW,
            HALF_M,
            HALF_R,
            SRC_BUF,
        ] {
            aux.bufs[i].1 = allocate_for(&*owner, aux.bufs[i].0, &local)?;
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
            batch.execute(&*owner)?;
        } else {
            owned_weights.bufs[0].1 =
                crate::exec::upload_initial(&*owner, owned_weights.bufs[0].0, blob_bytes(&head_prep.blob))?;
            for (i, prep) in block_preps.iter().enumerate() {
                owned_weights.bufs[1 + i].1 =
                    crate::exec::upload_initial(&*owner, owned_weights.bufs[1 + i].0, blob_bytes(&prep.blob))?;
            }
            for (i, p) in parts[1..].iter().enumerate() {
                aux.bufs[PRM + i].1 =
                    crate::exec::upload_initial(&*owner, aux.bufs[PRM + i].0, param_bytes(p))?;
            }
        }

        let scratch = Arc::new(scratch);
        let head_wt = owned_weights.bufs.remove(0);
        let mut head_bindings =
            vec![[vk::Buffer::null(); 2]; head_prep.layout.buffer_bytes.len() + 1];
        head_bindings[head_prep.weights] = [head_wt.0, head_wt.0];
        head_bindings[head_in_idx] = [aux.bufs[RGB].0, aux.bufs[RGB + 1].0];
        head_bindings[head_prep.output_idx] = [aux.bufs[FEAT].0, aux.bufs[FEAT + 1].0];
        for (slot, &(idx, _)) in head_scratch.iter().enumerate() {
            let b = scratch.buffer(slot);
            head_bindings[idx] = [b, b];
        }
        let head = Plan::finalize(
            owner.clone(),
            bank.clone(),
            Some(scratch.clone()),
            head_prep,
            head_bindings,
            vec![head_wt],
            0,
        )?;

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

        let compile = |code: &[u8], layout: vk::PipelineLayout| -> Result<vk::Pipeline> {
            let cache_guard = owner
                .pipeline_cache()
                .map(|c| c.read().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            let words = crate::decode_spv(code)?;
            let module =
                unsafe { d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None) }?;
            let made = unsafe {
                d.create_compute_pipelines(
                    cache,
                    &[vk::ComputePipelineCreateInfo::default()
                        .layout(layout)
                        .stage(
                            vk::PipelineShaderStageCreateInfo::default()
                                .stage(vk::ShaderStageFlags::COMPUTE)
                                .module(module)
                                .name(c"main"),
                        )],
                    None,
                )
            };
            unsafe { d.destroy_shader_module(module, None) };
            match made {
                Ok(v) => Ok(v[0]),
                Err((partial, e)) => {
                    for p in partial {
                        unsafe { d.destroy_pipeline(p, None) };
                    }
                    Err(e.into())
                }
            }
        };

        // Main 12-binding storage descriptor layout for buffer passes
        let std_bindings: Vec<_> = (0..BINDINGS)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let set_layout = unsafe {
            d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&std_bindings),
                None,
            )?
        };
        let layout = unsafe {
            d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(PUSH_BYTES as u32)]),
                None,
            )?
        };

        let mut p_colour = vk::Pipeline::null();
        let mut p_inputs = [vk::Pipeline::null(); 4];
        let mut p_pack_half = vk::Pipeline::null();
        let mut p_prev_down = vk::Pipeline::null();
        let mut pool = vk::DescriptorPool::null();
        let mut yuv_in = YuvIn {
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: [[vk::DescriptorSet::null(); FRAME_IN_SETS]; 2],
            next: [0; 2],
        };
        let mut img_pack = ImgPack {
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            next: 0,
        };

        let init_res: Result<(
            [vk::DescriptorSet; 2],
            [[vk::DescriptorSet; 2]; 2],
            [[vk::DescriptorSet; 2]; 3],
            vk::DescriptorSet,
            [vk::DescriptorSet; 2],
        )> = (|| {
            p_colour = compile(PASSES[0], layout)?;
            let in_off = if fp32 { 5 } else { 1 };
            for i in 0..4 {
                p_inputs[i] = compile(PASSES[in_off + i], layout)?;
            }
            p_pack_half = compile(PASSES[9], layout)?;
            p_prev_down = compile(PASSES[10], layout)?;

            // 2 colour + 4 input0 + 6 input1..3 + 1 pack_half + 2 prev_down = 15 sets
            let total_sets = 15u32;
            pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(total_sets)
                        .pool_sizes(&[vk::DescriptorPoolSize::default()
                            .ty(vk::DescriptorType::STORAGE_BUFFER)
                            .descriptor_count(total_sets * BINDINGS)]),
                    None,
                )?
            };
            let alloc = unsafe {
                d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&vec![set_layout; total_sets as usize]),
                )?
            };
            let mut alloc_it = alloc.into_iter();
            let b = |idx: usize| aux.bufs[idx].0;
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

            let sc0 = alloc_it.next().unwrap();
            let sc1 = alloc_it.next().unwrap();
            write_bufs(sc0, &[(11, b(SRC_BUF)), (10, b(RGB))]);
            write_bufs(sc1, &[(11, b(SRC_BUF)), (10, b(RGB + 1))]);

            let mut si0 = [[vk::DescriptorSet::null(); 2]; 2];
            for (ab, pair_sets) in si0.iter_mut().enumerate() {
                let (s0, s1) = (ab, 1 - ab);
                for (prev_s, dst_s) in pair_sets.iter_mut().enumerate() {
                    let s = alloc_it.next().unwrap();
                    write_bufs(
                        s,
                        &[
                            (0, b(RGB + s0)),
                            (1, b(RGB + s1)),
                            (2, b(FEAT + s0)),
                            (3, b(FEAT + s1)),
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
                for ab in 0..2usize {
                    let (s0, s1) = (ab, 1 - ab);
                    let s = alloc_it.next().unwrap();
                    let mut bindings_list = vec![
                        (0, b(RGB + s0)),
                        (1, b(RGB + s1)),
                        (2, b(FEAT + s0)),
                        (3, b(FEAT + s1)),
                        (9, b(PRM + i)),
                        (10, blocks[i].input().0),
                    ];
                    for j in 0..i {
                        bindings_list.push((4 + j as u32, blocks[j].output().0));
                    }
                    write_bufs(s, &bindings_list);
                    si13[i - 1][ab] = s;
                }
            }

            let sph = alloc_it.next().unwrap();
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

            let spd0 = alloc_it.next().unwrap();
            let spd1 = alloc_it.next().unwrap();
            write_bufs(spd0, &[(10, b(HALF_FLOW)), (11, b(PREV))]);
            write_bufs(spd1, &[(10, b(HALF_FLOW)), (11, b(PREV + 1))]);

            // colour_yuv layout (2 SAMPLED_IMAGE + 1 STORAGE_BUFFER)
            let img_ty = vk::DescriptorType::SAMPLED_IMAGE;
            let st_ty = vk::DescriptorType::STORAGE_BUFFER;
            let yuv_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(img_ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(img_ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(st_ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            yuv_in.set_layout = unsafe {
                d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&yuv_bindings),
                    None,
                )?
            };
            yuv_in.layout = unsafe {
                d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[yuv_in.set_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(PUSH_BYTES as u32)]),
                    None,
                )?
            };
            yuv_in.pipeline = compile(PASSES[12], yuv_in.layout)?;
            let yuv_sets = (2 * FRAME_IN_SETS) as u32;
            yuv_in.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(yuv_sets)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(img_ty)
                                .descriptor_count(2 * yuv_sets),
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(yuv_sets),
                        ]),
                    None,
                )?
            };
            let yuv_alloc = unsafe {
                d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(yuv_in.pool)
                        .set_layouts(&vec![yuv_in.set_layout; yuv_sets as usize]),
                )?
            };
            let mut yit = yuv_alloc.into_iter();
            for (k, slot_sets) in yuv_in.sets.iter_mut().enumerate() {
                let info = [vk::DescriptorBufferInfo::default()
                    .buffer(b(RGB + k))
                    .range(vk::WHOLE_SIZE)];
                for s in slot_sets.iter_mut() {
                    *s = yit.next().unwrap();
                    let w = [vk::WriteDescriptorSet::default()
                        .dst_set(*s)
                        .dst_binding(2)
                        .descriptor_type(st_ty)
                        .buffer_info(&info)];
                    unsafe { d.update_descriptor_sets(&w, &[]) };
                }
            }

            // pack_img layout (5 STORAGE_BUFFER + 2 STORAGE_IMAGE)
            let si_ty = vk::DescriptorType::STORAGE_IMAGE;
            let mut pk_bindings: Vec<_> = (0..5u32)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_type(st_ty)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            pk_bindings.extend([5u32, 6].map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(si_ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            }));
            img_pack.set_layout = unsafe {
                d.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&pk_bindings),
                    None,
                )?
            };
            img_pack.layout = unsafe {
                d.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[img_pack.set_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(PUSH_BYTES as u32)]),
                    None,
                )?
            };
            img_pack.pipeline = compile(PASSES[11], img_pack.layout)?;
            let img_sets_total = (2 * IMG_SETS) as u32;
            img_pack.pool = unsafe {
                d.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(img_sets_total)
                        .pool_sizes(&[
                            vk::DescriptorPoolSize::default()
                                .ty(st_ty)
                                .descriptor_count(5 * img_sets_total),
                            vk::DescriptorPoolSize::default()
                                .ty(si_ty)
                                .descriptor_count(2 * img_sets_total),
                        ]),
                    None,
                )?
            };
            let img_alloc = unsafe {
                d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(img_pack.pool)
                        .set_layouts(&vec![img_pack.set_layout; img_sets_total as usize]),
                )?
            };
            let mut iit = img_alloc.into_iter();
            for _ in 0..IMG_SETS {
                let pair = [iit.next().unwrap(), iit.next().unwrap()];
                for (ab, &set) in pair.iter().enumerate() {
                    let (s0, s1) = (ab, 1 - ab);
                    let infos = [
                        (0u32, b(RGB + s0)),
                        (1, b(RGB + s1)),
                        (2, b(HALF_M)),
                        (3, b(HALF_R)),
                        (4, b(HALF_FLOW)),
                    ]
                    .map(|(_, buf)| {
                        [vk::DescriptorBufferInfo::default()
                            .buffer(buf)
                            .range(vk::WHOLE_SIZE)]
                    });
                    let writes: Vec<_> = infos
                        .iter()
                        .enumerate()
                        .map(|(idx, inf)| {
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(idx as u32)
                                .descriptor_type(st_ty)
                                .buffer_info(inf)
                        })
                        .collect();
                    unsafe { d.update_descriptor_sets(&writes, &[]) };
                }
                img_pack.sets.push(pair);
            }

            Ok(([sc0, sc1], si0, si13, sph, [spd0, spd1]))
        })();

        let (sets_colour, sets_input0, sets_input13, sets_pack_half, sets_prev_down) =
            match init_res {
                Ok(v) => v,
                Err(e) => {
                    unsafe {
                        for p in [p_colour, p_pack_half, p_prev_down]
                            .into_iter()
                            .chain(p_inputs)
                        {
                            if p != vk::Pipeline::null() {
                                d.destroy_pipeline(p, None);
                            }
                        }
                        if pool != vk::DescriptorPool::null() {
                            d.destroy_descriptor_pool(pool, None);
                        }
                        d.destroy_pipeline_layout(layout, None);
                        d.destroy_descriptor_set_layout(set_layout, None);
                    }
                    yuv_in.destroy(d);
                    img_pack.destroy(d);
                    return Err(e);
                }
            };

        Ok(Self {
            owner,
            head,
            blocks,
            buffers: std::mem::take(&mut aux.bufs),
            set_layout,
            layout,
            pool,
            p_colour,
            p_inputs,
            p_pack_half,
            p_prev_down,
            sets_colour,
            sets_input0,
            sets_input13,
            sets_pack_half,
            sets_prev_down,
            yuv_in,
            img_pack,
            size,
            internal: [iw, ih],
            padded: [pw, ph],
            cam_scale,
            precision,
            allocated: used,
            slots: [None, None],
            last_pair_b: None,
            has_prev: false,
            prev_slot: 0,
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

    pub fn generic_steps(&self) -> usize {
        self.head.generic_steps()
            + self
                .blocks
                .iter()
                .map(Plan::generic_steps)
                .sum::<usize>()
    }

    /// Clear both endpoint caches and temporal `prev_flow` (e.g., on seek).
    pub fn reset(&mut self) {
        self.slots = [None, None];
        self.last_pair_b = None;
        self.has_prev = false;
    }

    /// Invalidate only temporal `prev_flow` across a detected scene cut while keeping endpoints cached.
    pub fn reset_prev(&mut self) {
        self.has_prev = false;
        self.last_pair_b = None;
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

    fn record_head_into(&mut self, cb: vk::CommandBuffer, slot: usize) -> Result<()> {
        barrier_compute(self.owner.device(), cb);
        self.head.set_slot(slot);
        let n = self.head.steps();
        unsafe { self.head.record_inner(cb, 0..n, None, false, false) }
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

    unsafe fn record_blocks_and_half(
        &mut self,
        cb: vk::CommandBuffer,
        ab_order: usize,
        use_prev: bool,
        prev_in_slot: usize,
        prev_out_slot: usize,
        push: &[u8; PUSH_BYTES],
    ) -> Result<()> {
        let d = self.owner.device().clone();
        let [pw, ph] = self.padded;
        let g = |a: u32, b: u32| [a.div_ceil(8), b.div_ceil(8), 1];

        let mut p_in = *push;
        p_in[20..24].copy_from_slice(&u32::from(use_prev).to_le_bytes());

        for i in 0..4usize {
            unsafe {
                barrier_compute(&d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_inputs[i]);
                let set = if i == 0 {
                    self.sets_input0[ab_order][prev_in_slot]
                } else {
                    self.sets_input13[i - 1][ab_order]
                };
                d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[set], &[]);
                d.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &p_in);
                let s = SCALES[i];
                let [gx, gy, gz] = g(pw / s, ph / s);
                d.cmd_dispatch(cb, gx, gy, gz);
                barrier_compute(&d, cb);
            }
            let n = self.blocks[i].steps();
            unsafe { self.blocks[i].record_inner(cb, 0..n, None, false, false)? };
        }

        unsafe {
            barrier_compute(&d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_pack_half);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.sets_pack_half],
                &[],
            );
            d.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, push);
            let [gx, gy, gz] = g(pw / 2, ph / 2);
            d.cmd_dispatch(cb, gx, gy, gz);

            barrier_compute(&d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_prev_down);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.sets_prev_down[prev_out_slot]],
                &[],
            );
            d.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, push);
            let [gx, gy, gz] = g(pw / 16, ph / 16);
            d.cmd_dispatch(cb, gx, gy, gz);
        }
        Ok(())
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
        frame_in_crop(self.size, a.extent, a.crop)?;
        frame_in_crop(self.size, b.extent, b.crop)?;
        let (sa, need_a, sb, need_b) = self.resolve_slots(a.id, b.id);
        let d = self.owner.device().clone();
        let [pw, ph] = self.padded;
        let g = |w: u32, h: u32| [w.div_ceil(8), h.div_ceil(8), 1];

        let old_slots = self.slots;
        let old_last_b = self.last_pair_b;
        let old_has_prev = self.has_prev;
        let old_prev_slot = self.prev_slot;

        let res: Result<()> = (|| {
            barrier(&d, cb);
            for (need, slot, frame) in [(need_a, sa, a), (need_b, sb, b)] {
                if !need {
                    continue;
                }
                let set = self.yuv_in.sets[slot][self.yuv_in.next[slot]];
                self.yuv_in.next[slot] = (self.yuv_in.next[slot] + 1) % FRAME_IN_SETS;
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
                let push = self.make_push(false, frame.crop, frame.ten, frame.matrix, frame.full_range);
                unsafe {
                    d.update_descriptor_sets(&writes, &[]);
                    d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.yuv_in.pipeline);
                    d.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        self.yuv_in.layout,
                        0,
                        &[set],
                        &[],
                    );
                    d.cmd_push_constants(
                        cb,
                        self.yuv_in.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        &push,
                    );
                    let [gx, gy, gz] = g(pw, ph);
                    d.cmd_dispatch(cb, gx, gy, gz);
                }
                self.record_head_into(cb, slot)?;
            }

            let ab_order = if sa == 0 { 0 } else { 1 };
            let use_prev =
                !cut_prev && self.has_prev && self.last_pair_b == Some(a.id) && a.id != b.id;
            let next_prev_slot = self.prev_slot ^ 1;
            let push = self.make_push(use_prev, a.crop, a.ten, a.matrix, a.full_range);
            unsafe {
                self.record_blocks_and_half(
                    cb,
                    ab_order,
                    use_prev,
                    self.prev_slot,
                    next_prev_slot,
                    &push,
                )?;
            }

            let pack_set = self.img_pack.sets[self.img_pack.next][ab_order];
            self.img_pack.next = (self.img_pack.next + 1) % self.img_pack.sets.len();
            let flow_inf = [vk::DescriptorImageInfo::default()
                .image_view(out.flow_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let meta_inf = [vk::DescriptorImageInfo::default()
                .image_view(out.meta_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(pack_set)
                    .dst_binding(5)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&flow_inf),
                vk::WriteDescriptorSet::default()
                    .dst_set(pack_set)
                    .dst_binding(6)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&meta_inf),
            ];
            unsafe {
                d.update_descriptor_sets(&writes, &[]);
                barrier_compute(&d, cb);
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.img_pack.pipeline);
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.img_pack.layout,
                    0,
                    &[pack_set],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.img_pack.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &push,
                );
                let [gx, gy, gz] = g(self.internal[0], self.internal[1]);
                d.cmd_dispatch(cb, gx, gy, gz);
                barrier(&d, cb);
            }
            self.slots[sa] = Some(a.id);
            self.slots[sb] = Some(b.id);
            self.last_pair_b = Some(b.id);
            self.has_prev = true;
            self.prev_slot = next_prev_slot;
            Ok(())
        })();

        if res.is_err() {
            self.slots = old_slots;
            self.last_pair_b = old_last_b;
            self.has_prev = old_has_prev;
            self.prev_slot = old_prev_slot;
        }
        res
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
        let g = |x: u32, y: u32| [x.div_ceil(8), y.div_ceil(8), 1];

        for (slot, ycc) in [(0usize, ycc0), (1usize, ycc1)] {
            let quads = pack::pack_quads(ycc, [3, h, w]);
            let qb: &[u8] =
                unsafe { std::slice::from_raw_parts(quads.as_ptr().cast::<u8>(), quads.len() * 4) };
            let owner = self.owner.clone();
            upload(&*owner, queue, queue_family, self.buffers[SRC_BUF].0, qb)?;
            crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| {
                unsafe {
                    barrier(&d, cb);
                    d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.p_colour);
                    d.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        self.layout,
                        0,
                        &[self.sets_colour[slot]],
                        &[],
                    );
                    d.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
                    let [gx, gy, gz] = g(pw, ph);
                    d.cmd_dispatch(cb, gx, gy, gz);
                }
                self.record_head_into(cb, slot)?;
                barrier(&d, cb);
                Ok(())
            })?;
        }

        let owner = self.owner.clone();
        crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| {
            unsafe {
                barrier(&d, cb);
                self.record_blocks_and_half(cb, 0, has_prev, 0, 1, &push)?;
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
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let flow_half = pack::unpack_quads(&fl_quads, [4, hh, hw]);
        let m_logit = m_bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let r_logit = r_bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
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

    /// Hot incremental pair GPU timing benchmark (`camflow-time`): 1 cached frame + 1 fresh `colour+head`,
    /// 4 pyramid blocks (`int8` Tensor Core / `fp32`), `pack_half`, `prev_flow_down`, and `pack_img`.
    pub fn measure_pair_ms(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
    ) -> Result<Vec<f64>> {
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
        let flow_view = flow_res.view;
        let meta_view = meta_res.view;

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
        let owner = self.owner.clone();
        let res = crate::exec::one_shot(&*owner, queue, queue_family, &mut |cb| unsafe {
            self.record_yuv(
                cb,
                &frame0,
                &frame1,
                true,
                CamOutput {
                    flow_view,
                    meta_view,
                },
            )
        });

        let mut timings = Vec::new();
        if res.is_ok() {
            let owner = self.owner.clone();
            let d = owner.device().clone();
            let mut next_id = 3u64;
            timings = measure(
                &*owner,
                1,
                queue,
                queue_family,
                valid_bits,
                warmup,
                runs,
                1,
                || false,
                &mut |cb, pool, _| {
                    let prev_id = next_id - 1;
                    let cur_id = next_id;
                    next_id += 1;
                    let fa = CamFrameIn {
                        id: prev_id,
                        ..frame0
                    };
                    let fb = CamFrameIn {
                        id: cur_id,
                        ..frame0
                    };
                    unsafe {
                        d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, pool, 0);
                        self.record_yuv(
                            cb,
                            &fa,
                            &fb,
                            false,
                            CamOutput {
                                flow_view,
                                meta_view,
                            },
                        )?;
                        d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, pool, 1);
                    }
                    Ok(())
                },
            )?;
        }

        drop(meta_res);
        drop(flow_res);
        res?;
        Ok(timings)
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
            for &(buf, mem) in &self.buffers {
                d.destroy_buffer(buf, None);
                if mem != vk::DeviceMemory::null() {
                    d.free_memory(mem, None);
                }
            }
            for p in [self.p_colour, self.p_pack_half, self.p_prev_down]
                .into_iter()
                .chain(self.p_inputs)
            {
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
        self.yuv_in.destroy(d);
        self.img_pack.destroy(d);
    }
}
