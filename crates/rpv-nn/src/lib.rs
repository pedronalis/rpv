//! Parser of the `.rpvnn` neural model file (contract: `lab/nn/FORMAT.md`), shapes and the memory plan.
//! `exec` runs a model on the GPU as one set of Vulkan compute dispatches per op.
mod coop_spv;
mod exec;
mod frame;
mod int8;
mod pack;
mod plan;
mod quant;
mod rife;
#[allow(dead_code)] // the generators run in build.rs and the tests
mod rife_wgsl;
mod sample;
mod sha256;
#[cfg(test)]
mod tests;
mod variant;

include!(concat!(env!("OUT_DIR"), "/nn-digest.rs"));

/// `RPV_NN_GENERIC=1` forces every int8 convolution onto the generic loop.
pub fn generic_forced() -> bool {
    std::env::var_os("RPV_NN_GENERIC").is_some_and(|v| v == "1")
}

/// `RPV_NN_NO_COOP=1` disables `VK_KHR_cooperative_matrix` kernels.
pub fn coop_disabled() -> bool {
    std::env::var_os("RPV_NN_NO_COOP").is_some_and(|v| v == "1")
}

/// `RPV_NN_FUSE2` overrides 2-layer vertical fusion (`1` = on, `0` = off, unset = default policy).
pub fn fuse2_mode() -> Option<bool> {
    match std::env::var("RPV_NN_FUSE2").ok().as_deref() {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// Stable SHA-256 digest of the shaders selected for this device/mode: restoration and RIFE digests
/// are tracked independently so editing one never invalidates the other's cached costs.
pub fn shaders_digest(coop: bool, generic: bool, paired: bool) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(36);
    bytes.extend_from_slice(if paired {
        &RIFE_SHADERS_DIGEST
    } else {
        &RESTORE_SHADERS_DIGEST
    });
    bytes.push(u8::from(coop));
    bytes.push(u8::from(generic));
    bytes.push(u8::from(paired));
    if !paired && coop && !generic {
        bytes.push(match fuse2_mode() {
            Some(true) => 2,
            Some(false) => 0,
            None => 1,
        });
    }
    sha256(&bytes)
}

pub use coop_spv::{CoopMatrixSupport, probe_coop_matrix_int8};

pub use exec::{
    BAND_GRAIN_MS, MAX_BANDS, PipelineBank, Plan, Precision, SampleProbe, band_counts, download,
    upload,
};
pub use frame::{FRAME_IN_SETS, FrameIn, FrameOut};
pub use rife::{ColorMatrix, Counters, Rife, RifeOptions, rife_hold};
use serde_json::Value;
pub use sha256::sha256;
use std::collections::HashMap;

/// Largest total activation memory a plan may use.
pub const NN_BUDGET: u64 = 768 << 20;

const MAGIC: &[u8; 8] = b"RPVNN\0\x01\0";
const ALIGN: u64 = 256;

#[derive(Debug)]
pub enum Error {
    Sha256Mismatch,
    Invalid(String),
    TooLarge { needed: u64, budget: u64 },
    Vulkan(ash::vk::Result),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl From<ash::vk::Result> for Error {
    fn from(e: ash::vk::Result) -> Self {
        Self::Vulkan(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

fn inv(m: impl Into<String>) -> Error {
    Error::Invalid(m.into())
}

pub(crate) fn decode_spv(compressed: &[u8]) -> Result<Vec<u32>> {
    let bytes = miniz_oxide::inflate::decompress_to_vec(compressed)
        .map_err(|_| inv("invalid neural shader stream"))?;
    if bytes.len() < 20 || bytes.len() % 4 != 0 || bytes[..4] != 0x0723_0203u32.to_le_bytes() {
        return Err(inv("invalid neural SPIR-V header"));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Relu,
    Tanh,
    /// Leaky ReLU (bundle parts): `x > 0 ? x : x slope`, the slope's float32 bits.
    Lrelu(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Conv2d {
        cin: u32,
        cout: u32,
        k: u8,
        stride: u8,
        pad: u8,
        dilation: u8,
        groups: u32,
    },
    PixelShuffle {
        r: u8,
    },
    PixelUnshuffle {
        r: u8,
    },
    Act(Activation),
    Add,
    Mul,
    Concat,
}

/// An operand: an activation (`0` is the model input, `i + 1` the output of op `i`) or a constant tensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operand {
    Value(usize),
    Const(usize),
}

pub(crate) struct Node {
    pub op: Op,
    pub inputs: Vec<Operand>,
    /// Constant indices of a `Conv2d` weight (OIHW) and optional bias.
    pub weight: Option<usize>,
    pub bias: Option<usize>,
    /// Activation scale of a `Conv2d` from the header's `int8` object.
    pub int8: Option<f32>,
}

pub(crate) struct Tensor {
    pub shape: Vec<u64>,
    pub data: Vec<f32>,
}

pub struct Model {
    pub(crate) nodes: Vec<Node>,
    pub(crate) consts: Vec<Tensor>,
    pub(crate) scale: u32,
    pub(crate) crop_to_scale: bool,
    pub(crate) input_channels: u32,
    /// Value index of the model output.
    pub(crate) output: usize,
    /// The header has an `int8` key (the file has an int8 form).
    pub(crate) has_int8: bool,
    /// `domain` "bundle-part" (`lab/nn/FORMAT.md`, "RIFE bundle"): the output convolution may run a variant.
    pub(crate) bundle: bool,
    /// `input_form` "int8-codes": the input holds int8 codes, no convolution counts as the first.
    pub(crate) input_codes: bool,
    /// `residual_skip` of a bundle part (None: no key, the residual add is not fused).
    pub(crate) residual_skip: Option<Skip>,
}

/// What the residual add of a bundle part adds: the float `h`, or the int8 codes of `h` the convolution read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    Float,
    Int8,
}

/// How the int8 simulation treats a `Conv2d` (`int8_plan` in `lab/nn/rpvnn.py`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConvRole {
    /// The constant residual-copy convolution: fully float32.
    Copy,
    /// The first other convolution: float input, quantised weights.
    FirstFloat,
    /// Quantised input (the header's scale) and weights.
    Quantised,
}

fn field<'a>(o: &'a Value, key: &str) -> Result<&'a Value> {
    o.get(key).ok_or_else(|| inv(format!("missing key {key}")))
}
fn uint(o: &Value, key: &str) -> Result<u64> {
    field(o, key)?
        .as_u64()
        .ok_or_else(|| inv(format!("{key} is not an unsigned integer")))
}
fn small<T: TryFrom<u64>>(o: &Value, key: &str, min: u64) -> Result<T> {
    let v = uint(o, key)?;
    if v < min {
        return Err(inv(format!("{key} below {min}")));
    }
    T::try_from(v).map_err(|_| inv(format!("{key} out of range")))
}
fn text<'a>(o: &'a Value, key: &str) -> Result<&'a str> {
    field(o, key)?
        .as_str()
        .ok_or_else(|| inv(format!("{key} is not a string")))
}
/// An `int8` scale: a finite number above 0 (as float32).
fn int8_scale(out: &str, v: &Value) -> Result<f32> {
    let x = v
        .as_f64()
        .ok_or_else(|| inv(format!("int8 scale of {out} is not a number")))?;
    let f = x as f32;
    if !(f.is_finite() && f > 0.0) {
        return Err(inv(format!(
            "int8 scale of {out} is not finite and above 0"
        )));
    }
    Ok(f)
}
fn names(o: &Value, key: &str) -> Result<Vec<String>> {
    let a = field(o, key)?
        .as_array()
        .ok_or_else(|| inv(format!("{key} is not a list")))?;
    a.iter()
        .map(|n| {
            n.as_str()
                .map(str::to_owned)
                .ok_or_else(|| inv(format!("{key}: not a name")))
        })
        .collect()
}

impl Model {
    pub fn parse(bytes: &[u8], expected_sha256: &[u8; 32]) -> Result<Model> {
        if sha256::sha256(bytes) != *expected_sha256 {
            return Err(Error::Sha256Mismatch);
        }
        if bytes.len() < 12 || bytes[..8] != MAGIC[..] {
            return Err(inv("bad magic or truncated before the header length"));
        }
        let hend = 12 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if hend > bytes.len() {
            return Err(inv("truncated header"));
        }
        let header_text =
            std::str::from_utf8(&bytes[12..hend]).map_err(|_| inv("header is not UTF-8"))?;
        let h: Value = serde_json::from_str(header_text)
            .map_err(|e| inv(format!("header is not JSON: {e}")))?;
        for key in [
            "ops",
            "tensors",
            "inputs",
            "outputs",
            "train_manifest_sha256",
            "scale",
            "domain",
        ] {
            field(&h, key).map_err(|_| inv(format!("header key {key} missing")))?;
        }
        let scale = uint(&h, "scale").map_err(|_| inv("scale is not an integer"))?;
        let bundle = match text(&h, "domain")? {
            "ycbcr444-coded" => false,
            "bundle-part" => true,
            _ => return Err(inv("unsupported domain or scale")),
        };
        if !(1..=2).contains(&scale) {
            return Err(inv("unsupported domain or scale"));
        }
        let (inputs, outputs) = (names(&h, "inputs")?, names(&h, "outputs")?);
        let (name_in, name_out) = match (inputs.as_slice(), outputs.as_slice()) {
            ([i], [o]) => (i.clone(), o.clone()),
            _ => return Err(inv("a model has exactly one input and one output")),
        };
        let crop_to_scale = match h.get("crop_to_scale") {
            None => true,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| inv("crop_to_scale is not a bool"))?,
        };
        let input_channels = match h.get("input_channels") {
            None => 3,
            Some(_) => small::<u32>(&h, "input_channels", 1)?,
        };

        let int8 = match h.get("int8") {
            None => None,
            Some(Value::Object(o)) => Some(o),
            Some(_) => return Err(inv("int8 is not an object")),
        };
        // The keys only a bundle part reads (any other file ignores them, as it always did).
        let (mut input_codes, mut residual_skip) = (false, None);
        if bundle {
            if scale != 1 || crop_to_scale {
                return Err(inv("bundle part: scale must be 1 and crop_to_scale false"));
            }
            input_codes = match h.get("input_form").map(Value::as_str) {
                None | Some(Some("float")) => false,
                Some(Some("int8-codes")) => true,
                _ => return Err(inv("bundle part: unknown input_form")),
            };
            if input_codes && (int8.is_none() || !input_channels.is_multiple_of(4)) {
                return Err(inv(
                    "bundle part: int8-codes input needs the int8 key and a multiple of 4 input channels",
                ));
            }
            residual_skip = match h.get("residual_skip").map(Value::as_str) {
                None => None,
                Some(Some("float")) => Some(Skip::Float),
                Some(Some("int8")) => Some(Skip::Int8),
                _ => return Err(inv("bundle part: unknown residual_skip")),
            };
        }

        // Constant tensors, in file order.
        let mut entries: Vec<&Value> = field(&h, "tensors")?
            .as_array()
            .ok_or_else(|| inv("tensors is not a list"))?
            .iter()
            .collect();
        entries.sort_by_key(|t| t.get("offset").and_then(Value::as_u64).unwrap_or(u64::MAX));
        let (mut consts, mut const_ix) = (Vec::new(), HashMap::new());
        let mut end = hend as u64;
        for t in entries {
            let name = text(t, "name")?;
            let shape: Vec<u64> = field(t, "shape")?
                .as_array()
                .ok_or_else(|| inv("tensor shape is not a list"))?
                .iter()
                .map(|d| d.as_u64().ok_or_else(|| inv("tensor shape entry")))
                .collect::<Result<_>>()?;
            let count = shape
                .iter()
                .try_fold(1u64, |a, &d| a.checked_mul(d))
                .ok_or_else(|| inv("tensor too large"))?;
            let (offset, len) = (uint(t, "offset")?, uint(t, "len")?);
            if text(t, "dtype")? != "f32" || Some(len) != count.checked_mul(4) {
                return Err(inv(format!("tensor {name}: dtype or length")));
            }
            if offset % ALIGN != 0 {
                return Err(inv(format!(
                    "tensor {name}: offset not a multiple of {ALIGN}"
                )));
            }
            if offset < end {
                return Err(inv(format!(
                    "tensor {name}: overlaps the header or the previous tensor"
                )));
            }
            if offset
                .checked_add(len)
                .is_none_or(|e| e > bytes.len() as u64)
            {
                return Err(inv(format!("tensor {name}: file is truncated")));
            }
            if const_ix.insert(name.to_owned(), consts.len()).is_some() {
                return Err(inv(format!("tensor {name}: duplicate")));
            }
            let raw = &bytes[offset as usize..(offset + len) as usize];
            let data = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            consts.push(Tensor { shape, data });
            end = offset + len;
        }
        if end != bytes.len() as u64 {
            return Err(inv("trailing bytes after the last tensor"));
        }
        if const_ix.contains_key(&name_in) {
            return Err(inv("the input name is also a tensor name"));
        }

        // Graph: operands resolved to indices, channel counts followed through every op.
        let mut values = HashMap::from([(name_in.clone(), 0usize)]);
        let mut chan = vec![input_channels];
        let mut nodes = Vec::new();
        for op in field(&h, "ops")?
            .as_array()
            .ok_or_else(|| inv("ops is not a list"))?
        {
            let kind = text(op, "op")?;
            let out = text(op, "out")?;
            let ins = names(op, "in")?;
            let arity_ok = match kind {
                "Concat" => ins.len() >= 2,
                "Add" | "Mul" => ins.len() == 2,
                "Conv2d" | "PixelShuffle" | "PixelUnshuffle" | "Act" => ins.len() == 1,
                _ => return Err(inv(format!("unknown op {kind}"))),
            };
            if !arity_ok {
                return Err(inv(format!("{kind}: wrong number of inputs")));
            }
            let mut inputs = Vec::new();
            for (j, n) in ins.iter().enumerate() {
                if *n == name_out {
                    return Err(inv(format!(
                        "{kind}: the model output {n} is consumed by a later op"
                    )));
                }
                inputs.push(if let Some(&v) = values.get(n) {
                    Operand::Value(v)
                } else if let Some(&c) = const_ix.get(n) {
                    if !(matches!(kind, "Add" | "Mul") && j == 1) {
                        return Err(inv(format!(
                            "{kind}: a constant may only be the second operand of Add or Mul"
                        )));
                    }
                    Operand::Const(c)
                } else {
                    return Err(inv(format!("{kind}: input {n} is not defined")));
                });
            }
            if values.contains_key(out) || const_ix.contains_key(out) {
                return Err(inv(format!(
                    "{kind}: output name {out} is not unique or is a tensor name"
                )));
            }
            let Operand::Value(first_v) = inputs[0] else {
                unreachable!("constants only come second")
            };
            let first = chan[first_v];
            let (mut weight, mut bias) = (None, None);
            let (parsed, out_c) = match kind {
                "Conv2d" => {
                    let (cin, cout, groups) = (
                        small::<u32>(op, "cin", 0)?,
                        small::<u32>(op, "cout", 0)?,
                        small::<u32>(op, "groups", 1)?,
                    );
                    let (k, stride, pad, dilation) = (
                        small::<u8>(op, "k", 1)?,
                        small::<u8>(op, "stride", 1)?,
                        small::<u8>(op, "pad", 0)?,
                        small::<u8>(op, "dilation", 1)?,
                    );
                    if cin == 0 || cout == 0 {
                        return Err(inv("Conv2d: zero channels"));
                    }
                    if cin % groups != 0 || cout % groups != 0 {
                        return Err(inv("Conv2d: cin and cout must be divisible by groups"));
                    }
                    if cin != first {
                        return Err(inv(format!(
                            "Conv2d: cin {cin} but the input has {first} channels"
                        )));
                    }
                    let w = *const_ix
                        .get(text(op, "weight")?)
                        .ok_or_else(|| inv("Conv2d: weight tensor missing"))?;
                    let want = [cout, cin / groups, k as u32, k as u32].map(u64::from);
                    if consts[w].shape != want {
                        return Err(inv("Conv2d: weight shape"));
                    }
                    weight = Some(w);
                    match field(op, "bias").unwrap_or(&Value::Null) {
                        Value::Null => {}
                        Value::String(b) => {
                            let b = *const_ix
                                .get(b)
                                .ok_or_else(|| inv("Conv2d: bias tensor missing"))?;
                            if consts[b].shape != [u64::from(cout)] {
                                return Err(inv("Conv2d: bias shape"));
                            }
                            bias = Some(b);
                        }
                        _ => return Err(inv("Conv2d: bias is not a name or null")),
                    }
                    (
                        Op::Conv2d {
                            cin,
                            cout,
                            k,
                            stride,
                            pad,
                            dilation,
                            groups,
                        },
                        cout,
                    )
                }
                "Act" => {
                    let a = match text(op, "kind")? {
                        "relu" => Activation::Relu,
                        "tanh" => Activation::Tanh,
                        "lrelu" => {
                            let slope = match op.get("slope") {
                                Some(v @ Value::Number(_)) => v.as_f64().unwrap_or(f64::NAN),
                                _ => f64::NAN,
                            };
                            if !(slope.is_finite() && slope > 0.0 && slope < 1.0) {
                                return Err(inv("Act lrelu: slope is not a number in (0, 1)"));
                            }
                            Activation::Lrelu((slope as f32).to_bits())
                        }
                        _ => return Err(inv("Act: unknown kind")),
                    };
                    (Op::Act(a), first)
                }
                "PixelShuffle" | "PixelUnshuffle" => {
                    let r = small::<u8>(op, "r", 1)?;
                    let rr = u32::from(r) * u32::from(r);
                    if kind == "PixelShuffle" {
                        if first % rr != 0 {
                            return Err(inv("PixelShuffle: channels not divisible by r*r"));
                        }
                        (Op::PixelShuffle { r }, first / rr)
                    } else {
                        (
                            Op::PixelUnshuffle { r },
                            first
                                .checked_mul(rr)
                                .ok_or_else(|| inv("PixelUnshuffle: too many channels"))?,
                        )
                    }
                }
                "Concat" => {
                    let total = inputs.iter().try_fold(0u32, |a, o| match o {
                        Operand::Value(v) => a.checked_add(chan[*v]),
                        Operand::Const(_) => None,
                    });
                    (
                        Op::Concat,
                        total.ok_or_else(|| inv("Concat: too many channels"))?,
                    )
                }
                _ => {
                    let ok = match inputs[1] {
                        Operand::Const(c) => {
                            consts[c].shape == [1] || consts[c].shape == [u64::from(first)]
                        }
                        Operand::Value(v) => chan[v] == first,
                    };
                    if !ok {
                        return Err(inv(format!(
                            "{kind}: constant must be [1] or [C], activations must agree in channels"
                        )));
                    }
                    (if kind == "Add" { Op::Add } else { Op::Mul }, first)
                }
            };
            let mut scale = None;
            if kind == "Conv2d"
                && let Some(v) = int8.and_then(|o| o.get(out))
            {
                scale = Some(int8_scale(out, v)?);
            }
            nodes.push(Node {
                op: parsed,
                inputs,
                weight,
                bias,
                int8: scale,
            });
            values.insert(out.to_owned(), chan.len());
            chan.push(out_c);
        }
        let output = match values.get(&name_out) {
            Some(&v) if v != 0 => v,
            _ => return Err(inv("output is not produced")),
        };
        let model = Model {
            nodes,
            consts,
            scale: scale as u32,
            crop_to_scale,
            input_channels,
            output,
            has_int8: int8.is_some(),
            bundle,
            input_codes,
            residual_skip,
        };
        if let Some(keys) = int8 {
            let conv_outs: Vec<&str> = h["ops"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|o| o["op"] == "Conv2d")
                .filter_map(|o| o["out"].as_str())
                .collect();
            if let Some(k) = keys.keys().find(|k| !conv_outs.contains(&k.as_str())) {
                return Err(inv(format!("int8 key {k} is not the out of a Conv2d")));
            }
            if model
                .conv_roles()
                .iter()
                .any(|(i, r)| *r == ConvRole::Quantised && model.nodes[*i].int8.is_none())
            {
                return Err(inv("a Conv2d with a quantised input has no int8 scale"));
            }
        }
        Ok(model)
    }

    /// Role of every `Conv2d` (node index, role) in graph order.
    pub(crate) fn conv_roles(&self) -> Vec<(usize, ConvRole)> {
        // An int8-codes input: every convolution reads codes, none counts as the first.
        let mut first = !self.input_codes;
        let mut roles = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            let Op::Conv2d { k, .. } = n.op else { continue };
            let w = &self.consts[n.weight.expect("conv weight")].data;
            let copy = k == 1 && n.bias.is_none() && w.iter().all(|&x| x == 0.0 || x == 1.0);
            roles.push((
                i,
                if copy {
                    ConvRole::Copy
                } else if first {
                    ConvRole::FirstFloat
                } else {
                    ConvRole::Quantised
                },
            ));
            first = first && copy;
        }
        roles
    }

    /// Per node, the scale the node's input is quantised with in the int8 simulation (0: not quantised).
    pub(crate) fn in_scales(&self, int8: bool) -> Vec<f32> {
        let mut scales = vec![0.0; self.nodes.len()];
        if int8 {
            for (i, role) in self.conv_roles() {
                if role == ConvRole::Quantised {
                    scales[i] = self.nodes[i].int8.expect("parse checks the scale");
                }
            }
        }
        scales
    }

    /// The steps of a plan of this model before any band split: one per node.
    pub fn steps(&self) -> usize {
        self.nodes.len()
    }

    /// Structural SHA-256 digest of the model's op graph (step count, op types and shapes, no weights).
    pub fn layout_digest(&self) -> [u8; 32] {
        let mut b = Vec::with_capacity(16 + self.nodes.len() * 16);
        b.extend_from_slice(&(self.nodes.len() as u32).to_le_bytes());
        b.extend_from_slice(&self.scale.to_le_bytes());
        b.extend_from_slice(&self.input_channels.to_le_bytes());
        b.push(u8::from(self.has_int8));
        b.push(u8::from(self.bundle));
        for n in &self.nodes {
            match n.op {
                Op::Conv2d {
                    cin,
                    cout,
                    k,
                    stride,
                    pad,
                    dilation,
                    groups,
                } => {
                    b.push(1);
                    b.extend_from_slice(&cin.to_le_bytes());
                    b.extend_from_slice(&cout.to_le_bytes());
                    b.extend_from_slice(&[k, stride, pad, dilation]);
                    b.extend_from_slice(&groups.to_le_bytes());
                }
                Op::PixelShuffle { r } => b.extend_from_slice(&[2, r]),
                Op::PixelUnshuffle { r } => b.extend_from_slice(&[3, r]),
                Op::Act(Activation::Relu) => b.push(4),
                Op::Act(Activation::Tanh) => b.push(5),
                Op::Act(Activation::Lrelu(bits)) => {
                    b.push(6);
                    b.extend_from_slice(&bits.to_le_bytes());
                }
                Op::Add => b.push(7),
                Op::Mul => b.push(8),
                Op::Concat => b.push(9),
            }
        }
        sha256(&b)
    }

    /// Whether the file has an int8 form (an `int8` header key).
    pub fn has_int8(&self) -> bool {
        self.has_int8
    }

    /// Activation scale of the `Conv2d` at node `node`, when the header gives one.
    pub fn int8_scale(&self, node: usize) -> Option<f32> {
        self.nodes.get(node).and_then(|n| n.int8)
    }

    /// Prunes the 128 unused `feat` channels (`at` 20..52 of each of the 4 phases) from `block4`'s
    /// final 208-channel convolution, leaving the 80 flow+mask channels in exact order.
    pub(crate) fn prune_block4_feat(&mut self) -> Result<()> {
        let last = self
            .output
            .checked_sub(1)
            .ok_or_else(|| inv("prune_block4_feat: no output node"))?;
        if last + 1 != self.nodes.len() {
            return Err(inv("prune_block4_feat: output is not the last node"));
        }
        let Op::Conv2d {
            cin,
            cout: 208,
            k,
            stride,
            pad,
            dilation,
            groups: 1,
        } = self.nodes[last].op
        else {
            return Err(inv(
                "prune_block4_feat: expected final Conv2d with cout=208 groups=1",
            ));
        };
        let w_idx = self.nodes[last]
            .weight
            .ok_or_else(|| inv("prune_block4_feat: missing weight"))?;
        let per_o = (cin * u32::from(k) * u32::from(k)) as usize;
        let old_w = &self.consts[w_idx].data;
        if old_w.len() != 208 * per_o {
            return Err(inv("prune_block4_feat: unexpected weight length"));
        }
        let mut new_w = Vec::with_capacity(80 * per_o);
        let mut new_b = self.nodes[last].bias.map(|_| Vec::with_capacity(80));
        for phase in 0..4usize {
            for at in 0..20usize {
                let o = phase * 52 + at;
                new_w.extend_from_slice(&old_w[o * per_o..(o + 1) * per_o]);
                if let (Some(b_idx), Some(dst_b)) = (self.nodes[last].bias, new_b.as_mut()) {
                    dst_b.push(self.consts[b_idx].data[o]);
                }
            }
        }
        let new_w_idx = self.consts.len();
        self.consts.push(Tensor {
            shape: vec![80, u64::from(cin), u64::from(k), u64::from(k)],
            data: new_w,
        });
        let new_b_idx = new_b.map(|data| {
            let idx = self.consts.len();
            self.consts.push(Tensor {
                shape: vec![80],
                data,
            });
            idx
        });
        self.nodes[last].op = Op::Conv2d {
            cin,
            cout: 80,
            k,
            stride,
            pad,
            dilation,
            groups: 1,
        };
        self.nodes[last].weight = Some(new_w_idx);
        if let Some(b) = new_b_idx {
            self.nodes[last].bias = Some(b);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn scale(&self) -> u32 {
        self.scale
    }
    #[cfg(test)]
    pub(crate) fn crop_to_scale(&self) -> bool {
        self.crop_to_scale
    }
    #[cfg(test)]
    pub(crate) fn input_channels(&self) -> u32 {
        self.input_channels
    }
}
