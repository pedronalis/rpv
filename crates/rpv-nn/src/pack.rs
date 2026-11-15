//! Host-side layouts: activations (NCHW `f32` to the quad layout) and the weight blob the shaders read.
use crate::{Model, Op, Operand, Result, inv};

/// `(c, h, w)` row-major floats to the activation layout: one `vec4` (four floats) per four channels,
/// index `((y * w + x) * ceil(c / 4) + ch / 4) * 4 + ch % 4`, padding channels zero.
pub(crate) fn pack_quads(data: &[f32], [c, h, w]: [u32; 3]) -> Vec<f32> {
    let (c, h, w) = (c as usize, h as usize, w as usize);
    let q = c.div_ceil(4);
    let mut out = vec![0.0; h * w * q * 4];
    for ch in 0..c {
        for y in 0..h {
            for x in 0..w {
                out[((y * w + x) * q + ch / 4) * 4 + ch % 4] = data[(ch * h + y) * w + x];
            }
        }
    }
    out
}

/// Inverse of [`pack_quads`].
pub(crate) fn unpack_quads(words: &[f32], [c, h, w]: [u32; 3]) -> Vec<f32> {
    let (c, h, w) = (c as usize, h as usize, w as usize);
    let q = c.div_ceil(4);
    let mut out = vec![0.0; c * h * w];
    for ch in 0..c {
        for y in 0..h {
            for x in 0..w {
                out[(ch * h + y) * w + x] = words[((y * w + x) * q + ch / 4) * 4 + ch % 4];
            }
        }
    }
    out
}

/// OIHW weights (`cout`, `cinpg`, `k`, `k`) to the layout of `conv.wgsl`: element
/// `((tap * cinpg + ci) * ceil(cout / 4) + o / 4) * 4 + o % 4`, `tap = ky * k + kx`, padding zero.
pub(crate) fn repack_conv(w: &[f32], cout: usize, cinpg: usize, k: usize) -> Vec<f32> {
    let oq = cout.div_ceil(4);
    let mut out = vec![0.0; k * k * cinpg * oq * 4];
    for o in 0..cout {
        for ci in 0..cinpg {
            for ky in 0..k {
                for kx in 0..k {
                    out[(((ky * k + kx) * cinpg + ci) * oq + o / 4) * 4 + o % 4] =
                        w[((o * cinpg + ci) * k + ky) * k + kx];
                }
            }
        }
    }
    out
}

fn put(blob: &mut Vec<f32>, data: &[f32]) -> Result<u32> {
    let at = u32::try_from(blob.len()).map_err(|_| inv("weights too large"))?;
    blob.extend_from_slice(data);
    blob.resize(blob.len().next_multiple_of(4), 0.0);
    Ok(at)
}

/// Every weight, bias and constant the nodes read, in one float array (each piece starts on a multiple of
/// four floats), and per node the float offsets `[weight or constant, bias]`. A convolution without a bias
/// gets a zero bias.
pub(crate) fn weight_blob(model: &Model) -> Result<(Vec<f32>, Vec<[u32; 2]>)> {
    let mut blob: Vec<f32> = Vec::new();
    let mut offsets = Vec::new();
    for n in &model.nodes {
        offsets.push(match (&n.op, n.inputs.get(1)) {
            (
                Op::Conv2d {
                    cin,
                    cout,
                    k,
                    groups,
                    ..
                },
                _,
            ) => {
                let w = &model.consts[n.weight.expect("conv weight")].data;
                let packed =
                    repack_conv(w, *cout as usize, (cin / groups) as usize, usize::from(*k));
                let wo = put(&mut blob, &packed)?;
                let mut bias = vec![0.0; (*cout as usize).next_multiple_of(4)];
                if let Some(b) = n.bias {
                    bias[..*cout as usize].copy_from_slice(&model.consts[b].data);
                }
                [wo, put(&mut blob, &bias)?]
            }
            (Op::Add | Op::Mul, Some(Operand::Const(c))) => {
                [put(&mut blob, &model.consts[*c].data)?, 0]
            }
            _ => [0, 0],
        });
    }
    Ok((blob, offsets))
}
