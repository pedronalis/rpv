//! Host-side layouts: activations (NCHW `f32` to the quad layout) and the weight blob the shaders read.
use crate::{ConvRole, Model, Op, Operand, Result, inv, quant};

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

fn put(blob: &mut Vec<u32>, data: &[u32]) -> Result<u32> {
    let at = u32::try_from(blob.len()).map_err(|_| inv("weights too large"))?;
    blob.extend_from_slice(data);
    blob.resize(blob.len().next_multiple_of(4), 0);
    Ok(at)
}

fn bits(data: &[f32]) -> Vec<u32> {
    data.iter().map(|x| x.to_bits()).collect()
}

/// Every weight, bias and constant the nodes read, in one word array (each piece starts on a multiple of four
/// words; floats are stored as their bits), and per node the word offsets `[weight or constant, bias,
/// multiplier]`. A convolution without a bias gets a zero bias. With `int8`, the weights of every convolution
/// the simulation quantises are the quantised weights times their scale (what the simulation convolves with);
/// a convolution in `variant` has its int8 weights packed for the variant instead (see
/// [`quant::pack_int8_conv`]), followed by the per-channel multiplier `s_act * s_weight` the bias is added to.
pub(crate) fn weight_blob(
    model: &Model,
    int8: bool,
    variant: &[bool],
    coop_k_tile: &[u32],
) -> Result<(Vec<u32>, Vec<[u32; 3]>)> {
    let mut blob: Vec<u32> = Vec::new();
    let mut offsets = Vec::new();
    let roles = model.conv_roles();
    for (i, n) in model.nodes.iter().enumerate() {
        offsets.push(match (&n.op, n.inputs.get(1)) {
            (
                Op::Conv2d {
                    cin,
                    cout,
                    k,
                    stride,
                    groups,
                    ..
                },
                _,
            ) => {
                let w = &model.consts[n.weight.expect("conv weight")].data;
                let (cout, k) = (*cout as usize, usize::from(*k));
                let quantised = int8
                    && roles
                        .iter()
                        .any(|&(r, role)| r == i && role != ConvRole::Copy);
                let coutp = cout.next_multiple_of(4);
                let mut bias = vec![0.0; coutp];
                if let Some(b) = n.bias {
                    bias[..cout].copy_from_slice(&model.consts[b].data);
                }
                if variant[i] {
                    let (q, scales) = quant::quantise_weights(w, cout);
                    let packed = if coop_k_tile[i] > 0 {
                        quant::pack_int8_conv_coop(
                            &q,
                            cout,
                            *cin as usize,
                            k,
                            usize::from(*stride),
                            coop_k_tile[i] as usize,
                        )
                    } else {
                        quant::pack_int8_conv(&q, cout, *cin as usize, k)
                    };
                    let wo = put(&mut blob, &packed)?;
                    let s_act = n.int8.expect("parse checks the scale");
                    let mut mult = vec![0.0; coutp];
                    for (m, s) in mult.iter_mut().zip(&scales) {
                        *m = s_act * s;
                    }
                    let mo = put(&mut blob, &bits(&mult))?;
                    [wo, put(&mut blob, &bits(&bias))?, mo]
                } else {
                    let dequantised;
                    let w = if quantised {
                        dequantised = quant::dequantised_weights(w, cout);
                        &dequantised
                    } else {
                        w
                    };
                    let packed = repack_conv(w, cout, (cin / groups) as usize, k);
                    let wo = put(&mut blob, &bits(&packed))?;
                    [wo, put(&mut blob, &bits(&bias))?, 0]
                }
            }
            (Op::Add | Op::Mul, Some(Operand::Const(c))) => {
                [put(&mut blob, &bits(&model.consts[*c].data))?, 0, 0]
            }
            _ => [0, 0, 0],
        });
    }
    Ok((blob, offsets))
}
