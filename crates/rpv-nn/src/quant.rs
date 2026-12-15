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

/// Int8 weights in `(k_chunk, tap, n_tile)` ColumnMajor tiles for `VK_KHR_cooperative_matrix`:
/// per `(k_chunk, tap, n_tile)`, 16 columns x `k_tile / 4` packed `u32` words
/// (`128` words for `k_tile=32`, `64` words for `k_tile=16`; channels/outputs past `cin`/`cout` zero-padded).
/// When `coop_spv::uses_pack2(cin as u32, k as u32, stride as u32, k_tile as u32)` holds,
/// consecutive horizontal tap pairs `(2*p, 2*p+1)` pack into the lower/upper 16 bytes of each `k_tile=32` column.
pub(crate) fn pack_int8_conv_coop(
    q: &[i8],
    cout: usize,
    cin: usize,
    k: usize,
    stride: usize,
    k_tile: usize,
) -> Vec<u32> {
    assert!(k_tile == 32 || k_tile == 16);
    let words_per_col = k_tile / 4;
    let tile_words = 16 * words_per_col;
    let n_tiles = cout.div_ceil(16);
    if crate::coop_spv::uses_pack2(cin as u32, k as u32, stride as u32, k_tile as u32) {
        let kx_pairs = k.div_ceil(2);
        let packed_taps = k * kx_pairs;
        let mut out = vec![0u32; packed_taps * n_tiles * tile_words];
        for o in 0..cout {
            let nt = o / 16;
            let ol = o % 16;
            for ci in 0..cin {
                for ky in 0..k {
                    for kx in 0..k {
                        let kp = kx / 2;
                        let ci_loc = (kx % 2) * 16 + ci;
                        let ql = ci_loc / 4;
                        let byte = ci_loc % 4;
                        let p_tap = ky * kx_pairs + kp;
                        let tap = ky * k + kx;
                        let idx = ((p_tap * n_tiles + nt) * 16 + ol) * words_per_col + ql;
                        let v = q[(o * cin + ci) * (k * k) + tap];
                        out[idx] |= u32::from(v as u8) << (8 * byte);
                    }
                }
            }
        }
        return out;
    }
    let k_chunks = cin.div_ceil(k_tile);
    let taps = k * k;
    let mut out = vec![0u32; k_chunks * taps * n_tiles * tile_words];
    for o in 0..cout {
        for ci in 0..cin {
            for tap in 0..taps {
                let kc = ci / k_tile;
                let ci_loc = ci % k_tile;
                let ql = ci_loc / 4;
                let byte = ci_loc % 4;
                let nt = o / 16;
                let ol = o % 16;
                let idx = (((kc * taps + tap) * n_tiles + nt) * 16 + ol) * words_per_col + ql;
                let v = q[(o * cin + ci) * taps + tap];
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
        for k_tile in [32usize, 16] {
            let words_per_col = k_tile / 4;
            let k_chunks = cin.div_ceil(k_tile);
            let n_tiles = cout.div_ceil(16);
            let packed = pack_int8_conv_coop(&q, cout, cin, k, 1, k_tile);
            assert_eq!(
                packed.len(),
                k_chunks * k * k * n_tiles * 16 * words_per_col
            );
            let read_byte = |tap: usize, o: usize, ci: usize| -> i8 {
                let kc = ci / k_tile;
                let ci_loc = ci % k_tile;
                let idx = (((kc * k * k + tap) * n_tiles + (o / 16)) * 16 + (o % 16))
                    * words_per_col
                    + (ci_loc / 4);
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
                        assert_eq!(
                            got, want,
                            "k_tile={k_tile} mismatch at tap={tap} o={o} ci={ci}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pack_int8_conv_coop_pack2_groups_horizontal_taps() {
        for k in [2usize, 3] {
            let (cin, cout) = (16usize, 16usize);
            let q: Vec<i8> = (0..(cout * cin * k * k))
                .map(|i| ((i as i32 * 11 % 241) - 120) as i8)
                .collect();
            let packed = pack_int8_conv_coop(&q, cout, cin, k, 1, 32);
            let kx_pairs = k.div_ceil(2);
            assert_eq!(packed.len(), k * kx_pairs * 16 * 8);
            for o in 0..cout {
                for ky in 0..k {
                    for kp in 0..kx_pairs {
                        let p_tap = ky * kx_pairs + kp;
                        for half in 0..2 {
                            let kx = kp * 2 + half;
                            for ci in 0..cin {
                                let ci_loc = half * 16 + ci;
                                let idx = ((p_tap * 16) + o) * 8 + ci_loc / 4;
                                let got = ((packed[idx] >> (8 * (ci % 4))) & 0xff) as u8 as i8;
                                let want = if kx < k {
                                    q[(o * cin + ci) * (k * k) + ky * k + kx]
                                } else {
                                    0
                                };
                                assert_eq!(got, want, "k={k} o={o} ky={ky} kx={kx} ci={ci}");
                            }
                        }
                    }
                }
            }
        }
    }
}
