//! Parser of the `.rpvnn` neural model file (contract: `lab/nn/FORMAT.md`), shapes and the memory plan.
//! `exec` runs a model on the GPU as one set of Vulkan compute dispatches per op.
mod exec;
mod pack;
mod plan;
mod sha256;
#[cfg(test)]
mod tests;

pub use exec::{Plan, Precision};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Relu,
    Tanh,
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
        if text(&h, "domain")? != "ycbcr444-coded" || !(1..=2).contains(&scale) {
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
            nodes.push(Node {
                op: parsed,
                inputs,
                weight,
                bias,
            });
            values.insert(out.to_owned(), chan.len());
            chan.push(out_c);
        }
        let output = match values.get(&name_out) {
            Some(&v) if v != 0 => v,
            _ => return Err(inv("output is not produced")),
        };
        Ok(Model {
            nodes,
            consts,
            scale: scale as u32,
            crop_to_scale,
            input_channels,
            output,
        })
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
