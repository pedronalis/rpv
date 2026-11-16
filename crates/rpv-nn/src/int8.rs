//! How the int8 path runs a model: which convolutions use a packed variant, which ReLU is fused into one, and in
//! which forms (float, packed int8) each value exists. A value exists in a form only when something reads it so.
use crate::{Activation, ConvRole, Model, Op, Operand, Result, inv, variant::Key};

/// Base shapes `(cin, cout, k)` with a variant (`variants.txt`, the file `build.rs` compiles).
const SHAPES: &str = include_str!("../variants.txt");

pub(crate) fn shapes() -> impl Iterator<Item = [u32; 3]> {
    SHAPES.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let v: Vec<u32> = l.split_whitespace().map(|x| x.parse().unwrap()).collect();
        [v[0], v[1], v[2]]
    })
}

pub(crate) struct Forms {
    /// Per node: the convolution runs a packed variant.
    pub variant: Vec<bool>,
    /// Per node: a ReLU absorbed by the convolution before it; the node has no dispatch.
    pub skipped: Vec<bool>,
    /// Per value: the step (node index) whose dispatches write it.
    pub producer: Vec<usize>,
    /// Per value: written as float (false: nothing reads it as float, or it is absent).
    pub float: Vec<bool>,
    /// Per value: written packed with this scale.
    pub packed: Vec<Option<f32>>,
    /// Per value: nothing exists for it (the raw output of a convolution that fused its ReLU).
    pub absent: Vec<bool>,
    /// Per node: the value the node's step writes as its result (the ReLU's value when fused).
    pub result: Vec<usize>,
}

impl Forms {
    /// All float, nothing fused: the fp32 path and the generic loop shape.
    pub(crate) fn floats(model: &Model) -> Forms {
        let n = model.nodes.len();
        Forms {
            variant: vec![false; n],
            skipped: vec![false; n],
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
        let shapes: Vec<[u32; 3]> = shapes().collect();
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
            f.variant[i] = use_variants
                && role == ConvRole::Quantised
                && input != 0
                && i + 1 != model.output
                && stride == 1
                && dilation == 1
                && groups == 1
                && u32::from(pad) == u32::from(k) / 2
                && cin % 4 == 0
                && shapes.contains(&[cin, cout, u32::from(k)]);
        }
        // The scale of a packed value: every variant that reads it must agree.
        for (i, node) in model.nodes.iter().enumerate() {
            if !f.variant[i] {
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
        // A ReLU that is the only reader of a variant's result is fused into it.
        for i in 0..n {
            let v = i + 1;
            if let [j] = readers[v][..]
                && f.variant[i]
                && matches!(model.nodes[j].op, Op::Act(Activation::Relu))
            {
                f.skipped[j] = true;
                f.absent[v] = true;
                f.producer[j + 1] = i;
                f.result[i] = j + 1;
            }
        }
        // Float forms: a variant's result is written as float only when the model output or a reader other than
        // a variant needs it (a value nothing reads goes somewhere too); every other op always writes float,
        // the packing pass reads it from there.
        for (v, rs) in readers.iter().enumerate() {
            let by_variant = v > 0 && f.variant[f.producer[v]];
            f.float[v] = !f.absent[v]
                && (!by_variant
                    || v == model.output
                    || rs.is_empty()
                    || rs.iter().any(|&r| !f.variant[r]));
        }
        Ok(f)
    }

    /// The variant key of convolution node `i`.
    pub(crate) fn key(&self, model: &Model, i: usize) -> Key {
        let Op::Conv2d { cin, cout, k, .. } = model.nodes[i].op else {
            unreachable!()
        };
        let e = self.result[i];
        Key {
            cin,
            cout,
            k: k.into(),
            relu: e != i + 1,
            fout: self.float[e],
            pout: self.packed[e].is_some(),
        }
    }

    /// Whether the packed form of value `v` is written by a separate pass (its producer is not a variant).
    pub(crate) fn quant_pass(&self, v: usize) -> bool {
        self.packed[v].is_some() && !(v > 0 && self.variant[self.producer[v]])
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
