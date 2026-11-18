//! How the int8 path runs a model: which convolutions use a packed variant, which ReLU is fused into one, and in
//! which forms (float, packed int8) each value exists. A value exists in a form only when something reads it so.
use crate::{Activation, ConvRole, Model, Op, Operand, Result, inv, variant::Epi, variant::Key};

/// Base shapes `(cin, cout, k, stride)` with a variant (`variants.txt`, the file `build.rs` compiles): the packed ones, and
/// the ones of a first convolution (a line with `f`).
const SHAPES: &str = include_str!("../variants.txt");

/// `(shape, split)` of every line: `s2` is stride 2, `xN` the split-output form (0: not split).
fn lines(float_input: bool) -> impl Iterator<Item = ([u32; 4], u32)> {
    SHAPES
        .lines()
        .filter(move |l| l.split_whitespace().any(|w| w == "f") == float_input)
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            let v: Vec<u32> = words[..3].iter().map(|x| x.parse().unwrap()).collect();
            let stride = if words.contains(&"s2") { 2 } else { 1 };
            let split = words
                .iter()
                .find_map(|w| w.strip_prefix('x').and_then(|n| n.parse().ok()))
                .unwrap_or(0);
            ([v[0], v[1], v[2], stride], split)
        })
}

pub(crate) fn shapes() -> impl Iterator<Item = [u32; 4]> {
    lines(false).map(|(s, _)| s)
}

/// The split of the variant of `shape` (the first line that lists it).
fn split_of(shape: [u32; 4], fin: bool) -> u32 {
    lines(fin).find(|(s, _)| *s == shape).map_or(0, |(_, x)| x)
}

/// Whether a variant exists for the shape with this epilogue (every output form of it is compiled together).
fn has_variant(shape: [u32; 4], fin: bool, epi: Epi) -> bool {
    crate::exec::VARIANTS.iter().any(|(k, _)| {
        [k.cin, k.cout, k.k, k.stride] == shape && k.fin == fin && k.epi == epi
    })
}

/// What a convolution's variant does after the accumulation, and what it reads for it.
#[derive(Clone, Copy)]
pub(crate) struct Tail {
    pub epi: Epi,
    /// Attn: the two values added before the multiplication, read as float tensors.
    pub sources: [usize; 2],
    /// Prelu: the two `Mul` nodes whose constants it applies.
    pub consts: [usize; 2],
}

const NO_TAIL: Tail = Tail {
    epi: Epi::None,
    sources: [0; 2],
    consts: [0; 2],
};

pub(crate) struct Forms {
    /// Per node: the convolution runs a variant.
    pub variant: Vec<bool>,
    /// Per node: the variant reads its float input (the first convolution).
    pub fin: Vec<bool>,
    /// Per node: what the variant does after the accumulation.
    pub tail: Vec<Tail>,
    /// Per node: absorbed by the convolution before it (the tail of its epilogue); the node has no dispatch.
    pub skipped: Vec<bool>,
    /// Per node: a Concat that writes the packed form directly.
    pub concat_packed: Vec<bool>,
    /// Per value: the step (node index) whose dispatches write it.
    pub producer: Vec<usize>,
    /// Per value: written as float (false: nothing reads it as float, or it is absent).
    pub float: Vec<bool>,
    /// Per value: written packed with this scale.
    pub packed: Vec<Option<f32>>,
    /// Per value: nothing exists for it (an intermediate of a fused tail).
    pub absent: Vec<bool>,
    /// Per node: the value the node's step writes as its result (the tail's last value when fused).
    pub result: Vec<usize>,
}

/// Channels of every value.
fn channels(model: &Model) -> Vec<u32> {
    let mut c = vec![model.input_channels];
    for n in &model.nodes {
        let of = |o: &Operand| match o {
            Operand::Value(v) => c[*v],
            Operand::Const(_) => unreachable!(),
        };
        let a = of(&n.inputs[0]);
        c.push(match n.op {
            Op::Conv2d { cout, .. } => cout,
            Op::PixelShuffle { r } => a / (u32::from(r) * u32::from(r)),
            Op::PixelUnshuffle { r } => a * u32::from(r) * u32::from(r),
            Op::Concat => n.inputs.iter().map(of).sum(),
            _ => a,
        });
    }
    c
}

impl Forms {
    /// All float, nothing fused: the fp32 path and the generic loop shape.
    pub(crate) fn floats(model: &Model) -> Forms {
        let n = model.nodes.len();
        Forms {
            variant: vec![false; n],
            fin: vec![false; n],
            tail: vec![NO_TAIL; n],
            skipped: vec![false; n],
            concat_packed: vec![false; n],
            producer: (0..=n).map(|v| v.saturating_sub(1)).collect(),
            float: vec![true; n + 1],
            packed: vec![None; n + 1],
            absent: vec![false; n + 1],
            result: (0..n).map(|i| i + 1).collect(),
        }
    }

    /// The forms of the int8 path; without `use_variants` no convolution gets a variant (the generic loop shape).
    pub(crate) fn int8(model: &Model, use_variants: bool) -> Result<Forms> {
        let n = model.nodes.len();
        let mut f = Forms::floats(model);
        let mut readers: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (i, node) in model.nodes.iter().enumerate() {
            for o in &node.inputs {
                if let Operand::Value(v) = o {
                    readers[*v].push(i);
                }
            }
        }
        let shapes: Vec<[u32; 4]> = shapes().collect();
        let first_shapes: Vec<[u32; 4]> = lines(true).map(|(s, _)| s).collect();
        for (i, role) in model.conv_roles() {
            let node = &model.nodes[i];
            let Op::Conv2d {
                cin,
                cout,
                k,
                stride,
                pad,
                dilation,
                groups,
            } = node.op
            else {
                unreachable!()
            };
            let Operand::Value(input) = node.inputs[0] else {
                unreachable!()
            };
            let shape = [cin, cout, u32::from(k), u32::from(stride)];
            let plain = use_variants
                && i + 1 != model.output
                && (stride == 1 || stride == 2)
                && dilation == 1
                && groups == 1
                && u32::from(pad) == u32::from(k) / 2;
            f.variant[i] = plain
                && match role {
                    ConvRole::Quantised => {
                        input != 0 && cin.is_multiple_of(4) && shapes.contains(&shape)
                    }
                    ConvRole::FirstFloat => first_shapes.contains(&shape),
                    ConvRole::Copy => false,
                };
            f.fin[i] = f.variant[i] && role == ConvRole::FirstFloat;
        }
        // The scale of a packed value: every variant that reads it must agree.
        for (i, node) in model.nodes.iter().enumerate() {
            if !f.variant[i] || f.fin[i] {
                continue;
            }
            let Operand::Value(input) = node.inputs[0] else {
                unreachable!()
            };
            let s = node.int8.expect("parse checks the scale");
            match f.packed[input] {
                Some(t) if t != s => {
                    return Err(inv(
                        "two convolutions read one tensor with different int8 scales",
                    ));
                }
                _ => f.packed[input] = Some(s),
            }
        }
        // What follows a variant folds into it when the intermediate values have no other reader.
        let channels = channels(model);
        let only = |v: usize| match readers[v][..] {
            [j] => Some(j),
            _ => None,
        };
        let constant = |j: usize| match (&model.nodes[j].op, &model.nodes[j].inputs[..]) {
            (Op::Mul, [Operand::Value(a), Operand::Const(_)]) => Some(*a),
            _ => None,
        };
        let relu = |j: usize| match (&model.nodes[j].op, &model.nodes[j].inputs[..]) {
            (Op::Act(Activation::Relu), [Operand::Value(a)]) => Some(*a),
            _ => None,
        };
        for i in 0..n {
            if !f.variant[i] {
                continue;
            }
            let v = i + 1;
            let Op::Conv2d {
                cin,
                cout,
                k,
                stride,
                ..
            } = model.nodes[i].op
            else {
                unreachable!()
            };
            let shape = [cin, cout, u32::from(k), u32::from(stride)];
            let fin = f.fin[i];
            let fold =
                |f: &mut Forms, tail: Tail, nodes: &[usize], values: &[usize], last: usize| {
                    for &j in nodes {
                        f.skipped[j] = true;
                    }
                    for &x in values {
                        f.absent[x] = true;
                    }
                    f.tail[i] = tail;
                    f.producer[last + 1] = i;
                    f.result[i] = last + 1;
                };
            // PReLU: `Mul(y, c0)`, `Act relu`, `Act relu(y)`, `Mul(., c1)`, `Add(relu(y), .)`.
            if let [a, b] = readers[v][..]
                && cout.is_multiple_of(4)
                && has_variant(shape, fin, Epi::Prelu)
            {
                let (m0, r1) = if constant(a).is_some() {
                    (a, b)
                } else {
                    (b, a)
                };
                if constant(m0) == Some(v)
                    && relu(r1) == Some(v)
                    && let Some(r0) = only(m0 + 1)
                    && relu(r0) == Some(m0 + 1)
                    && let Some(m1) = only(r0 + 1)
                    && constant(m1) == Some(r0 + 1)
                    && let Some(add) = only(m1 + 1)
                    && only(r1 + 1) == Some(add)
                    && matches!(model.nodes[add].op, Op::Add)
                    && add + 1 != model.output
                {
                    fold(
                        &mut f,
                        Tail {
                            epi: Epi::Prelu,
                            sources: [0; 2],
                            consts: [m0, m1],
                        },
                        &[m0, r0, r1, m1, add],
                        &[v, m0 + 1, r0 + 1, m1 + 1, r1 + 1],
                        add,
                    );
                    continue;
                }
            }
            // Residual: `Add(y, h)` with `h` this convolution's own input (same shape), then `Act relu`; `h` is read
            // packed (the convolution's input) or, with RPV_NN_SKIP_FLOAT=1 (timing), as a float tensor.
            if let Some(j) = only(v)
                && matches!(model.nodes[j].op, Op::Add)
                && let [Operand::Value(x), Operand::Value(y)] = model.nodes[j].inputs[..]
                && let Operand::Value(h) = model.nodes[i].inputs[0]
                && ((x == v && y == h) || (y == v && x == h))
                && let Some(r) = only(j + 1)
                && relu(r) == Some(j + 1)
                && r + 1 != model.output
                && !fin
                && cin == cout
                && stride == 1
            {
                let epi = if std::env::var_os("RPV_NN_SKIP_FLOAT").is_some_and(|x| x == "1") {
                    Epi::ResF
                } else {
                    Epi::Res
                };
                if has_variant(shape, fin, epi) {
                    fold(
                        &mut f,
                        Tail {
                            epi,
                            sources: [h, h],
                            consts: [0; 2],
                        },
                        &[j, r],
                        &[v, j + 1],
                        r,
                    );
                    continue;
                }
            }
            let Some(j) = only(v) else { continue };
            match model.nodes[j].op {
                Op::Act(Activation::Relu) => {
                    fold(
                        &mut f,
                        Tail {
                            epi: Epi::Relu,
                            ..NO_TAIL
                        },
                        &[j],
                        &[v],
                        j,
                    );
                }
                // The SPAN attention tail: `Act tanh`, then `Mul(Add(a, b), tanh)`; `a` and `b` exist before
                // this step.
                Op::Act(Activation::Tanh)
                    if cout.is_multiple_of(4) && has_variant(shape, fin, Epi::Attn) =>
                {
                    if let Some(m) = only(j + 1)
                        && let (Op::Mul, [Operand::Value(x), Operand::Value(y)]) =
                            (&model.nodes[m].op, &model.nodes[m].inputs[..])
                        && let s = if *x == j + 1 { *y } else { *x }
                        && s > 0
                        && matches!(model.nodes[s - 1].op, Op::Add)
                        && only(s) == Some(m)
                        && let [Operand::Value(a), Operand::Value(b)] =
                            model.nodes[s - 1].inputs[..]
                        && f.producer[a] < i
                        && f.producer[b] < i
                        && channels[a] == cout
                        && channels[b] == cout
                        && m + 1 != model.output
                    {
                        fold(
                            &mut f,
                            Tail {
                                epi: Epi::Attn,
                                sources: [a, b],
                                consts: [0; 2],
                            },
                            &[j, s - 1, m],
                            &[v, j + 1, s],
                            m,
                        );
                    }
                }
                _ => {}
            }
        }
        // Reads: a variant reads its input packed (the first convolution: float), every other op reads float;
        // a folded tail reads its extra sources as float at the convolution's step.
        let mut float_read = vec![false; n + 1];
        for (i, node) in model.nodes.iter().enumerate() {
            if f.skipped[i] {
                continue;
            }
            if !f.variant[i] || f.fin[i] {
                for o in &node.inputs {
                    if let Operand::Value(v) = o {
                        float_read[*v] = true;
                    }
                }
            }
            if matches!(f.tail[i].epi, Epi::Attn | Epi::ResF) {
                for x in f.tail[i].sources {
                    float_read[x] = true;
                }
            }
        }
        // A Concat of at most four inputs, each a multiple of four channels, whose result only variants read
        // packed is written packed once.
        for (i, node) in model.nodes.iter().enumerate() {
            let v = i + 1;
            f.concat_packed[i] = use_variants
                && matches!(node.op, Op::Concat)
                && node.inputs.len() <= 4
                && node
                    .inputs
                    .iter()
                    .all(|o| matches!(o, Operand::Value(x) if channels[*x].is_multiple_of(4)))
                && !float_read[v]
                && v != model.output
                && !readers[v].is_empty()
                && f.packed[v].is_some();
        }
        // Float forms: a variant's result is written as float only when the model output or a reader other than
        // a variant needs it (a value nothing reads goes somewhere too); every other op writes float (the
        // packing pass reads it from there) unless it is a packed Concat.
        for (v, rs) in readers.iter().enumerate() {
            let by_variant = v > 0 && f.variant[f.producer[v]];
            f.float[v] = !f.absent[v]
                && !(v > 0 && f.concat_packed[v - 1])
                && (!by_variant || v == model.output || rs.is_empty() || float_read[v]);
        }
        Ok(f)
    }

    /// The variant key of convolution node `i`.
    pub(crate) fn key(&self, model: &Model, i: usize) -> Key {
        let Op::Conv2d {
            cin,
            cout,
            k,
            stride,
            ..
        } = model.nodes[i].op
        else {
            unreachable!()
        };
        let e = self.result[i];
        Key {
            cin,
            cout,
            k: k.into(),
            fin: self.fin[i],
            epi: self.tail[i].epi,
            fout: self.float[e],
            pout: self.packed[e].is_some(),
            stride: stride.into(),
            split: split_of([cin, cout, k.into(), stride.into()], self.fin[i]),
        }
    }

    /// Whether the packed form of value `v` is written by a separate pass (its producer is not a variant and
    /// not a packed Concat).
    pub(crate) fn quant_pass(&self, v: usize) -> bool {
        self.packed[v].is_some()
            && !(v > 0 && (self.variant[self.producer[v]] || self.concat_packed[v - 1]))
    }

    /// Number of convolutions that run the generic loop with quantise-on-read.
    pub(crate) fn generic_steps(&self, model: &Model) -> usize {
        model
            .conv_roles()
            .iter()
            .filter(|&&(i, role)| role == ConvRole::Quantised && !self.variant[i])
            .count()
    }
}
