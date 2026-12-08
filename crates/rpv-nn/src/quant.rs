//! The int8 quantiser of `lab/nn/FORMAT.md`, "Int8 execution": symmetric, zero point 0, round half to even,
//! clamped to +-127; weights with one scale per output channel.

/// `clamp(roundeven(x / s), -127, 127)`, `x / s` in float32.
pub(crate) fn quantise(x: f32, s: f32) -> i32 {
    (x / s).round_ties_even().clamp(-127.0, 127.0) as i32
}

/// `s_c = max |w[c, :, :, :]| / 127` for OIHW weights with `cout` output channels (`1.0` for an all-zero channel).
pub(crate) fn weight_scales(w: &[f32], cout: usize) -> Vec<f32> {
    let per = w.len() / cout;
    w.chunks(per)
        .map(|c| {
            let s = c.iter().fold(0.0f32, |m, x| m.max(x.abs())) / 127.0;
            if s == 0.0 { 1.0 } else { s }
        })
        .collect()
}

/// Quantised OIHW weights and their per-output-channel scales.
pub(crate) fn quantise_weights(w: &[f32], cout: usize) -> (Vec<i8>, Vec<f32>) {
    let scales = weight_scales(w, cout);
    let per = w.len() / cout;
    let q = w
        .iter()
        .enumerate()
        .map(|(i, &x)| quantise(x, scales[i / per]) as i8)
        .collect();
    (q, scales)
}

/// The quantised weights times their scale, in float32: what the simulation convolves with.
pub(crate) fn dequantised_weights(w: &[f32], cout: usize) -> Vec<f32> {
    let (q, s) = quantise_weights(w, cout);
    let per = w.len() / cout;
    q.iter()
        .enumerate()
        .map(|(i, &x)| f32::from(x) * s[i / per])
        .collect()
}

#[cfg(test)]
/// Four int8 values in one word, the first in the lowest byte.
pub(crate) fn pack4(q: [i32; 4]) -> u32 {
    q.iter()
        .enumerate()
        .fold(0, |w, (i, &x)| w | (u32::from(x as i8 as u8) << (8 * i)))
}

/// Int8 weights in the layout of the packed convolution variants: one word per (tap, input quad, output channel),
/// index `((tap * ceil(cin / 4) + q) * 4 * ceil(cout / 4) + o`, `tap = ky * k + kx`; the four bytes are the input
/// channels `4 q .. 4 q + 3`, channels past `cin` and outputs past `cout` zero.
pub(crate) fn pack_int8_conv(q: &[i8], cout: usize, cin: usize, k: usize) -> Vec<u32> {
    let (cq, coutp) = (cin.div_ceil(4), cout.div_ceil(4) * 4);
    let mut out = vec![0u32; k * k * cq * coutp];
    for o in 0..cout {
        for ci in 0..cin {
            for tap in 0..k * k {
                let v = q[(o * cin + ci) * k * k + tap];
                out[(tap * cq + ci / 4) * coutp + o] |= u32::from(v as u8) << (8 * (ci % 4));
            }
        }
    }
    out
}

/// Int8 weights in 32x16 ColumnMajor tiles for `VK_KHR_cooperative_matrix`: per `(tap, k_chunk, n_tile)`,
/// 16 columns x 8 packed `u32` words = 128 words (channels/outputs past `cin`/`cout` zero-padded).
pub(crate) fn pack_int8_conv_coop(q: &[i8], cout: usize, cin: usize, k: usize) -> Vec<u32> {
    let (k_chunks, n_tiles) = (cin.div_ceil(32), cout.div_ceil(16));
    let mut out = vec![0u32; k * k * k_chunks * n_tiles * 128];
    for o in 0..cout {
        for ci in 0..cin {
            for tap in 0..k * k {
                let kc = ci / 32;
                let ci_loc = ci % 32;
                let ql = ci_loc / 4;
                let byte = ci_loc % 4;
                let nt = o / 16;
                let ol = o % 16;
                let idx = (((tap * k_chunks + kc) * n_tiles + nt) * 16 + ol) * 8 + ql;
                let v = q[(o * cin + ci) * k * k + tap];
                out[idx] |= u32::from(v as u8) << (8 * byte);
            }
        }
    }
    out
}

#[cfg(test)]
mod coop_pack_tests {
    use super::*;

    #[test]
    fn pack_int8_conv_coop_pads_and_places_columns() {
        let (cin, cout, k) = (24usize, 24usize, 3usize);
        let q: Vec<i8> = (0..(cout * cin * k * k))
            .map(|i| ((i as i32 * 7 % 251) - 125) as i8)
            .collect();
        let packed = pack_int8_conv_coop(&q, cout, cin, k);
        assert_eq!(packed.len(), k * k * 1 * 2 * 128);
        let read_byte = |tap: usize, o: usize, ci: usize| -> i8 {
            let idx =
                (((tap * 1 + (ci / 32)) * 2 + (o / 16)) * 16 + (o % 16)) * 8 + ((ci % 32) / 4);
            ((packed[idx] >> (8 * (ci % 4))) & 0xff) as u8 as i8
        };
        for o in 0..32 {
            for ci in 0..32 {
                for tap in 0..9 {
                    let got = read_byte(tap, o, ci);
                    let want = if o < cout && ci < cin {
                        q[(o * cin + ci) * 9 + tap]
                    } else {
                        0
                    };
                    assert_eq!(got, want, "mismatch at tap={tap} o={o} ci={ci}");
                }
            }
        }
    }
}
