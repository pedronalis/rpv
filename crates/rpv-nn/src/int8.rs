//! How the int8 path runs a model: which convolutions use a packed variant, which ReLU is fused into one, and in
//! which forms (float, packed int8) each value exists. A value exists in a form only when something reads it so.
use crate::{
    Activation, ConvRole, Model, Op, Operand, Result, Skip, inv, variant::Epi, variant::Key,
};

/// Base shapes `(cin, cout, k, stride)` with a variant (`variants.txt`, the file `build.rs` compiles): the packed ones, and
/// the ones of a first convolution (a line with `f`).
const SHAPES: &str = include_str!("../variants.txt");

/// `(shape, split, px, tile)` of every line a model reads: `s2` is stride 2, `xN` the split-output form (0: not
/// split), `pN` the output pixels per invocation (1 without it), `l` their input tile in workgroup memory. A line
/// with `n` is read only by a model that is not a bundle part, and before the shared lines: a restoration
/// network's shape never changes what a bundle part (RIFE) runs, and the reverse.
fn lines(float_input: bool, bundle: bool) -> impl Iterator<Item = ([u32; 4], u32, u32, bool)> {
    let own = |l: &&str| l.split_whitespace().any(|w| w == "n");
    let standalone = SHAPES.lines().filter(move |l| !bundle && own(l));
    standalone
        .chain(SHAPES.lines().filter(move |l| !own(l)))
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
            let px = words
                .iter()
                .find_map(|w| w.strip_prefix('p').and_then(|n| n.parse().ok()))
                .unwrap_or(1);
            ([v[0], v[1], v[2], stride], split, px, words.contains(&"l"))
        })
}

fn is_own_shape(shape: [u32; 4], fin: bool) -> bool {
    SHAPES
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| l.split_whitespace().any(|w| w == "n"))
        .filter(|l| l.split_whitespace().any(|w| w == "f") == fin)
        .any(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            let v: Vec<u32> = words[..3].iter().map(|x| x.parse().unwrap()).collect();
            let stride = if words.contains(&"s2") { 2 } else { 1 };
            [v[0], v[1], v[2], stride] == shape
        })
}

pub(crate) fn shapes(bundle: bool) -> impl Iterator<Item = [u32; 4]> {
    lines(false, bundle).map(|(s, ..)| s)
}

/// The split of the variant of `shape` (the first line that lists it).
fn split_of(shape: [u32; 4], fin: bool, bundle: bool) -> u32 {
    lines(fin, bundle)
        .find(|(s, ..)| *s == shape)
        .map_or(0, |(_, x, ..)| x)
}

/// Whether the variant of `shape` reads its input tile from workgroup memory (the first line that lists it).
fn tile_of(shape: [u32; 4], fin: bool, bundle: bool) -> bool {
    lines(fin, bundle)
        .find(|(s, ..)| *s == shape)
        .is_some_and(|(.., t)| t)
}

/// The output pixels per invocation of the variant of `shape` (the first line that lists it).
fn px_of(shape: [u32; 4], fin: bool, bundle: bool) -> u32 {
    lines(fin, bundle)
        .find(|(s, ..)| *s == shape)
        .map_or(1, |(_, _, p, _)| p)
}

/// Whether the variant of `shape` this model reads (its first line) has this epilogue (every output form of it is
/// compiled together).
fn has_variant(shape: [u32; 4], fin: bool, epi: Epi, bundle: bool) -> bool {
    let (split, px, tile) = (
        split_of(shape, fin, bundle),
        px_of(shape, fin, bundle),
        tile_of(shape, fin, bundle),
    );
    crate::exec::VARIANTS.iter().any(|(k, _)| {
        [k.cin, k.cout, k.k, k.stride] == shape
            && k.fin == fin
            && k.epi == epi
            && (k.split, k.px, k.tile) == (split, px, tile)
    })
}

/// What a convolution's variant does after the accumulation, and what it reads for it.
#[derive(Clone, Copy)]
pub(crate) struct Tail {
    pub epi: Epi,
    /// Attn: the two values added before the multiplication, Add: the model input (twice); read as float tensors.
    pub sources: [usize; 2],
    /// Prelu: the two `Mul` nodes whose constants it applies.
    pub consts: [usize; 2],
    /// Lrelu, ResL: the slope's float32 bits.
    pub slope: u32,
}

const NO_TAIL: Tail = Tail {
    epi: Epi::None,
    sources: [0; 2],
    consts: [0; 2],
    slope: 0,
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
    /// Per node: an `Add` with the int8 skip of a bundle part (`residual_skip` "int8", int8 path): the operand
    /// that is `h` (0 or 1) and the activation scale `h` is quantised with.
    pub skip: Vec<Option<(usize, f32)>>,
    /// Per node: an `Add` of two `PixelShuffle`s (same factor) that nothing else reads, run as one shuffle pass
    /// of the sum: the two shuffles' inputs and the factor. The shuffles are skipped and their outputs absent.
    pub shuffle_add: Vec<Option<([usize; 2], u8)>>,
    /// Per node: a shuffle sum whose second source is the output of this 1x1 convolution (float input, nothing
    /// else reads it): the pass computes the convolution in its own order and reads the convolution's input,
    /// which is then the second source of `shuffle_add`. The convolution is skipped and its output absent.
    pub shuffle_conv: Vec<Option<usize>>,
    /// Per node: fused second `3x3 s=1` PReLU partner `(j, intermediate_scale)` absorbed into `i`.
    pub fused_pair: Vec<Option<(usize, f32)>>,
    /// The model output holds packed scalar luma floats (no chroma/pad channels).
    pub luma_only: bool,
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
            skip: vec![None; n],
            shuffle_add: vec![None; n],
            shuffle_conv: vec![None; n],
            fused_pair: vec![None; n],
            luma_only: false,
        }
    }

    /// The forms of the int8 path; without `use_variants` no convolution gets a variant (the generic loop shape).
    #[cfg(test)]
    pub(crate) fn int8(model: &Model, use_variants: bool) -> Result<Forms> {
        Self::int8_with_luma(model, use_variants, false)
    }

    pub(crate) fn int8_with_luma(
        model: &Model,
        use_variants: bool,
        luma_only: bool,
    ) -> Result<Forms> {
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
        let shapes: Vec<[u32; 4]> = shapes(model.bundle).collect();
        let first_shapes: Vec<[u32; 4]> = lines(true, model.bundle).map(|(s, ..)| s).collect();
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
            // A bundle part's output convolution runs a variant too (no other model's does), and only a bundle
            // part gets the variants ce9dd42 added (stride 2, even k, split output): other models keep their steps.
            let fin_role = role == ConvRole::FirstFloat;
            let original = stride == 1
                && k % 2 == 1
                && (split_of(shape, fin_role, model.bundle) == 0
                    || (!model.bundle && is_own_shape(shape, fin_role)));
            let plain = use_variants
                && (i + 1 != model.output || model.bundle)
                && (original || model.bundle)
                && (stride == 1 || stride == 2)
                && dilation == 1
                && groups == 1
                && u32::from(pad) == u32::from(k) / 2;
            f.variant[i] = plain
                && match role {
                    ConvRole::Quantised => {
                        (input != 0 || model.input_codes)
                            && cin.is_multiple_of(4)
                            && shapes.contains(&shape)
                    }
                    ConvRole::FirstFloat => first_shapes.contains(&shape),
                    ConvRole::Copy => false,
                };
            f.fin[i] = f.variant[i] && role == ConvRole::FirstFloat;
        }
        // The int8 skip (FORMAT, "RIFE bundle"): `Add(y, h)` (either order) with `y` a quantised convolution of `h`
        // adds the codes of `h` that convolution read, times its activation scale.
        if model.residual_skip == Some(Skip::Int8) {
            let roles = model.conv_roles();
            let quantised = |c: usize| {
                roles
                    .iter()
                    .any(|&(r, role)| r == c && role == ConvRole::Quantised)
            };
            for (j, node) in model.nodes.iter().enumerate() {
                let (Op::Add, [Operand::Value(x), Operand::Value(y)]) =
                    (&node.op, &node.inputs[..])
                else {
                    continue;
                };
                for (conv_out, other, at) in [(*x, *y, 1), (*y, *x, 0)] {
                    if conv_out > 0
                        && quantised(conv_out - 1)
                        && model.nodes[conv_out - 1].inputs[0] == Operand::Value(other)
                    {
                        f.skip[j] = Some((
                            at,
                            model.nodes[conv_out - 1]
                                .int8
                                .expect("parse checks the scale"),
                        ));
                        break;
                    }
                }
            }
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
        let lrelu = |j: usize| match (&model.nodes[j].op, &model.nodes[j].inputs[..]) {
            (Op::Act(Activation::Lrelu(slope)), [Operand::Value(a)]) => Some((*a, *slope)),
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
                && has_variant(shape, fin, Epi::Prelu, model.bundle)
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
                            slope: 0,
                        },
                        &[m0, r0, r1, m1, add],
                        &[v, m0 + 1, r0 + 1, m1 + 1, r1 + 1],
                        add,
                    );
                    continue;
                }
            }
            // Residual (a bundle part with `residual_skip` only; no other model folds it): `Add(y, h)` with `h` this
            // convolution's own input (same shape), then `Act relu` or `lrelu`; `h` is read packed (the codes the
            // convolution read, "int8") or as a float tensor ("float", ReLU only).
            if let Some(skip) = model.residual_skip
                && let Some(j) = only(v)
                && matches!(model.nodes[j].op, Op::Add)
                && let [Operand::Value(x), Operand::Value(y)] = model.nodes[j].inputs[..]
                && let Operand::Value(h) = model.nodes[i].inputs[0]
                && ((x == v && y == h) || (y == v && x == h))
                && let Some(r) = only(j + 1)
                && r + 1 != model.output
                && !fin
                && cin == cout
                && stride == 1
            {
                let (epi, slope) = match (skip, relu(r), lrelu(r)) {
                    (Skip::Int8, Some(a), _) if a == j + 1 => (Epi::Res, 0),
                    (Skip::Float, Some(a), _) if a == j + 1 => (Epi::ResF, 0),
                    (Skip::Int8, _, Some((a, s))) if a == j + 1 => (Epi::ResL, s),
                    _ => (Epi::None, 0),
                };
                if epi != Epi::None && has_variant(shape, fin, epi, model.bundle) {
                    fold(
                        &mut f,
                        Tail {
                            epi,
                            sources: [h, h],
                            consts: [0; 2],
                            slope,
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
                Op::Act(Activation::Lrelu(slope))
                    if has_variant(shape, fin, Epi::Lrelu, model.bundle) =>
                {
                    fold(
                        &mut f,
                        Tail {
                            epi: Epi::Lrelu,
                            slope,
                            ..NO_TAIL
                        },
                        &[j],
                        &[v],
                        j,
                    );
                }
                // A 1x model's last sum, its output convolution plus the model input: the output has the input's
                // size (no crop), and the input is a float tensor that exists before this step.
                Op::Add
                    if model.scale == 1
                        && !model.input_codes
                        && j + 1 == model.output
                        && stride == 1
                        && channels[0] == cout
                        && matches!(model.nodes[j].inputs[..], [Operand::Value(x), Operand::Value(y)] if (x, y) == (v, 0) || (x, y) == (0, v))
                        && (has_variant(shape, fin, Epi::Add, model.bundle)
                            || (luma_only
                                && cout == 3
                                && has_variant(shape, fin, Epi::AddY, model.bundle))) =>
                {
                    let epi = if luma_only
                        && cout == 3
                        && has_variant(shape, fin, Epi::AddY, model.bundle)
                    {
                        f.luma_only = true;
                        Epi::AddY
                    } else {
                        Epi::Add
                    };
                    fold(&mut f, Tail { epi, ..NO_TAIL }, &[j], &[v], j);
                }
                // The SPAN attention tail: `Act tanh`, then `Mul(Add(a, b), tanh)`; `a` and `b` exist before
                // this step.
                Op::Act(Activation::Tanh)
                    if cout.is_multiple_of(4)
                        && has_variant(shape, fin, Epi::Attn, model.bundle) =>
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
                                slope: 0,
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
        // `Add(PixelShuffle(a), PixelShuffle(b))`: a permutation commutes with the element-wise sum, so one pass
        // that sums the two shuffled reads writes the same floats.
        for (i, node) in model.nodes.iter().enumerate() {
            let shuffled = |o: &Operand| match *o {
                Operand::Value(x)
                    if x > 0 && readers[x] == [i] && !f.skipped[x - 1] && !f.absent[x] =>
                {
                    match (&model.nodes[x - 1].op, &model.nodes[x - 1].inputs[..]) {
                        (Op::PixelShuffle { r }, [Operand::Value(src)]) if !f.absent[*src] => {
                            Some((*src, *r))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if let (Op::Add, [x, y]) = (&node.op, &node.inputs[..])
                && !f.skipped[i]
                && f.skip[i].is_none()
                && let (Some((a, r)), Some((b, rb))) = (shuffled(x), shuffled(y))
                && r == rb
            {
                for o in [x, y] {
                    let Operand::Value(v) = *o else {
                        unreachable!()
                    };
                    f.skipped[v - 1] = true;
                    f.absent[v] = true;
                }
                f.shuffle_add[i] = Some(([a, b], r));
            }
        }
        // A shuffle-sum source made by a 1x1 convolution of a float input (the 2x network's upsampled skip) is
        // computed in the pass: the same fused multiply-adds in the same order, then the bias, so the same floats.
        let roles = model.conv_roles();
        for i in 0..n {
            let Some(([a, b], r)) = f.shuffle_add[i] else {
                continue;
            };
            let fusable = |s: usize| {
                let c = s.checked_sub(1)?;
                let (
                    Op::Conv2d {
                        k: 1,
                        stride: 1,
                        pad: 0,
                        dilation: 1,
                        groups: 1,
                        ..
                    },
                    [Operand::Value(src)],
                ) = (&model.nodes[c].op, &model.nodes[c].inputs[..])
                else {
                    return None;
                };
                let float_in = roles
                    .iter()
                    .any(|&(j, role)| j == c && role != ConvRole::Quantised);
                (float_in
                    && readers[s].len() == 1
                    && s != model.output
                    && !f.skipped[c]
                    && !f.variant[c]
                    && !f.absent[s]
                    && !f.absent[*src]
                    && f.packed[s].is_none())
                .then_some((c, *src))
            };
            // Float addition commutes exactly, so the convolution's side always goes second.
            let (keep, (c, src)) = match (fusable(b), fusable(a)) {
                (Some(cb), _) => (a, cb),
                (None, Some(ca)) => (b, ca),
                (None, None) => continue,
            };
            f.skipped[c] = true;
            f.absent[c + 1] = true;
            f.shuffle_add[i] = Some(([keep, src], r));
            f.shuffle_conv[i] = Some(c);
        }
        // Fuse `tail (cout=12, s=1) + PixelShuffle(r=2) + Add(PixelShuffle(conv1(src_in)))` into one pass.
        for i in 0..n {
            let Some(([v_tail, src_in], 2)) = f.shuffle_add[i] else {
                continue;
            };
            let Some(conv1_i) = f.shuffle_conv[i] else {
                continue;
            };
            let Some(tail_i) = v_tail.checked_sub(1) else {
                continue;
            };
            if !f.variant[tail_i]
                || f.fin[tail_i]
                || f.skipped[tail_i]
                || f.tail[tail_i].epi != Epi::None
                || f.packed[v_tail].is_some()
                || f.result[tail_i] != v_tail
                || readers[v_tail].len() != 1
                || (src_in > 0 && f.producer[src_in] >= tail_i)
            {
                continue;
            }
            let Op::Conv2d {
                cin: t_cin,
                cout: 12,
                k: t_k,
                stride: 1,
                ..
            } = model.nodes[tail_i].op
            else {
                continue;
            };
            if t_k % 2 == 0 {
                continue;
            }
            let Op::Conv2d {
                cin: c1_cin,
                cout: 12,
                k: 1,
                stride: 1,
                pad: 0,
                dilation: 1,
                groups: 1,
            } = model.nodes[conv1_i].op
            else {
                continue;
            };
            if c1_cin > 4
                || !has_variant(
                    [t_cin, 12, u32::from(t_k), 1],
                    false,
                    Epi::Shuffle2xAdd,
                    model.bundle,
                )
            {
                continue;
            }
            f.skipped[i] = true;
            f.absent[v_tail] = true;
            f.shuffle_add[i] = None;
            f.shuffle_conv[i] = None;
            f.tail[tail_i] = Tail {
                epi: Epi::Shuffle2xAdd,
                sources: [src_in, conv1_i],
                consts: [conv1_i, 0],
                slope: c1_cin,
            };
            f.producer[i + 1] = tail_i;
            f.result[tail_i] = i + 1;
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
            if matches!(f.tail[i].epi, Epi::Attn | Epi::ResF | Epi::Add | Epi::AddY) {
                for x in f.tail[i].sources {
                    float_read[x] = true;
                }
            } else if f.tail[i].epi == Epi::Shuffle2xAdd {
                float_read[f.tail[i].sources[0]] = true;
            }
            if let Some((sources, _)) = f.shuffle_add[i] {
                for x in sources {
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
        // An int8-codes input read packed is the plan's input itself (the caller writes the codes packed); nothing
        // packs it on the device, so it cannot also be read as float.
        if model.input_codes && f.packed[0].is_some() {
            if float_read[0] {
                return Err(inv("an int8-codes input is read both packed and as float"));
            }
            f.float[0] = false;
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
            split: split_of(
                [cin, cout, k.into(), stride.into()],
                self.fin[i],
                model.bundle,
            ),
            px: px_of(
                [cin, cout, k.into(), stride.into()],
                self.fin[i],
                model.bundle,
            ),
            tile: tile_of(
                [cin, cout, k.into(), stride.into()],
                self.fin[i],
                model.bundle,
            ),
        }
    }

    /// Whether the packed form of value `v` is written by a separate pass (its producer is not a variant and
    /// not a packed Concat).
    pub(crate) fn quant_pass(&self, v: usize) -> bool {
        self.packed[v].is_some()
            && !(v > 0 && (self.variant[self.producer[v]] || self.concat_packed[v - 1]))
    }

    /// Fuses consecutive `ch -> ch` `3x3 s=1 p=1` PReLU packed-INT8 convolutions (`ch ∈ {24, 32}`)
    /// into a single SMEM-resident pair `(i, j)` when `e1` has no other reader and is not an output.
    pub(crate) fn fuse_pairs(&mut self, model: &Model, allow_ch24: bool, allow_ch32: bool) {
        if !allow_ch24 && !allow_ch32 {
            return;
        }
        let n = model.nodes.len();
        let mut readers: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (i, node) in model.nodes.iter().enumerate() {
            if self.skipped[i] {
                continue;
            }
            for o in &node.inputs {
                if let Operand::Value(v) = o {
                    readers[*v].push(i);
                }
            }
            for &x in &self.tail[i].sources {
                if x != 0 {
                    readers[x].push(i);
                }
            }
            if let Some((sources, _)) = self.shuffle_add[i] {
                for x in sources {
                    if x != 0 {
                        readers[x].push(i);
                    }
                }
            }
        }
        let is_fusible_conv = |f: &Forms, idx: usize, expected_ch: Option<u32>| -> Option<u32> {
            if !f.variant[idx] || f.fin[idx] || f.skipped[idx] || f.tail[idx].epi != Epi::Prelu {
                return None;
            }
            let Op::Conv2d {
                cin,
                cout,
                k: 3,
                stride: 1,
                pad: 1,
                dilation: 1,
                groups: 1,
            } = model.nodes[idx].op
            else {
                return None;
            };
            if cin != cout || expected_ch.is_some_and(|c| c != cin) {
                return None;
            }
            let allowed = (cin == 24 && allow_ch24) || (cin == 32 && allow_ch32);
            allowed.then_some(cin)
        };
        for i in 0..n {
            let Some(ch) = is_fusible_conv(self, i, None) else {
                continue;
            };
            let e1 = self.result[i];
            if e1 == model.output || self.absent[e1] || self.float[e1] {
                continue;
            }
            let Some(s1_out) = self.packed[e1] else {
                continue;
            };
            let [j] = readers[e1][..] else {
                continue;
            };
            if j <= i || is_fusible_conv(self, j, Some(ch)).is_none() {
                continue;
            }
            if model.nodes[j].inputs != [Operand::Value(e1)] {
                continue;
            }
            let e2 = self.result[j];
            if e2 == model.output || self.float[e2] || self.packed[e2].is_none() {
                continue;
            }
            self.fused_pair[i] = Some((j, s1_out));
            self.skipped[j] = true;
            self.absent[e1] = true;
            self.packed[e1] = None;
            self.result[i] = e2;
            self.producer[e2] = i;
        }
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
