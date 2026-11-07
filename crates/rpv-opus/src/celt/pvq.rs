//! Pyramid vector quantisation and the pulse-index codebook.
//!
//! The codebook is the one defined by RFC 6716, Section 4.3.4. Rather than storing a table of
//! combination counts, the decoder builds the needed row of `U(n, k)` on the fly. The same
//! recurrence drives the bit cost of every pulse vector, so the allocation and the vector
//! decoding always agree.

use crate::range::RangeDecoder;

pub const MAX_PSEUDO: i32 = 40;

/// Pulse count encoded by a pseudo-log index.
pub fn get_pulses(index: i32) -> i32 {
    if index < 8 {
        index
    } else {
        (8 + (index & 7)) << ((index >> 3) - 1)
    }
}

/// `U(n, 0..=k+1)` and `V(n, k)` for the given shape.
///
/// The caller guarantees that `V` fits in 32 bits, which the bit allocation does by capping
/// every band at the rate the codebook can represent.
pub fn urow(n: usize, k: usize, u: &mut [u32]) -> u32 {
    let length = k + 2;
    u[0] = 0;
    u[1] = 1;
    let mut index = 2usize;
    while index < length {
        u[index] = (2 * index as u32) - 1;
        index += 1;
    }
    let mut row = 2usize;
    while row < n {
        unext(&mut u[1..], k + 1, 1);
        row += 1;
    }
    u[k].wrapping_add(u[k + 1])
}

fn unext(u: &mut [u32], length: usize, mut previous: u32) {
    let mut index = 1usize;
    while index < length {
        let next = u[index].wrapping_add(u[index - 1]).wrapping_add(previous);
        u[index - 1] = previous;
        previous = next;
        index += 1;
    }
    u[length - 1] = previous;
}

fn uprev(u: &mut [u32], length: usize, mut previous: u32) {
    let mut index = 1usize;
    while index < length {
        let next = u[index].wrapping_sub(u[index - 1]).wrapping_sub(previous);
        u[index - 1] = previous;
        previous = next;
        index += 1;
    }
    u[length - 1] = previous;
}

/// Decodes one pulse vector of `n` samples with `k` pulses, returning its squared norm.
pub fn decode_pulses(decoder: &mut RangeDecoder<'_>, y: &mut [i32], n: usize, k: usize) -> f32 {
    let mut u = vec![0u32; k + 2];
    let total = urow(n, k, &mut u);
    let mut index = decoder.decode_uint(total);
    let mut norm = 0.0f32;
    let mut pulses = k;
    for slot in y.iter_mut().take(n) {
        let positive = u[pulses + 1];
        let mut sign = 0i32;
        if index >= positive {
            index -= positive;
            sign = -1;
        }
        let mut count = pulses;
        let mut boundary = u[count];
        while boundary > index {
            count -= 1;
            boundary = u[count];
        }
        index -= boundary;
        let magnitude = (pulses - count) as i32;
        let value = (magnitude + sign) ^ sign;
        *slot = value;
        norm += (value * value) as f32;
        uprev(&mut u, count + 2, 0);
        pulses = count;
    }
    norm
}

/// Rotates the pulse vector to spread its energy, as a decoder-only inverse rotation.
pub fn exp_rotation(x: &mut [f32], direction: i32, stride: usize, k: usize, spread: i32) {
    const FACTORS: [usize; 3] = [15, 10, 5];
    let len = x.len();
    if 2 * k >= len || spread == 0 {
        return;
    }
    let factor = FACTORS[(spread - 1) as usize];
    let gain = len as f32 / (len + factor * k) as f32;
    let theta = 0.5 * gain * gain;
    let cosine = (0.5 * std::f32::consts::PI * theta).cos();
    let sine = (0.5 * std::f32::consts::PI * (1.0 - theta)).cos();
    let mut stride2 = 0usize;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let len = len / stride;
    for index in 0..stride {
        let block = &mut x[index * len..index * len + len];
        if direction < 0 {
            if stride2 != 0 {
                rotate1(block, stride2, sine, cosine);
            }
            rotate1(block, 1, cosine, sine);
        } else {
            rotate1(block, 1, cosine, -sine);
            if stride2 != 0 {
                rotate1(block, stride2, sine, -cosine);
            }
        }
    }
}

fn rotate1(x: &mut [f32], stride: usize, cosine: f32, sine: f32) {
    let len = x.len();
    let negative = -sine;
    for index in 0..len - stride {
        let first = x[index];
        let second = x[index + stride];
        x[index + stride] = cosine * second + sine * first;
        x[index] = cosine * first + negative * second;
    }
    if len > 2 * stride {
        for index in (0..=len - 2 * stride - 1).rev() {
            let first = x[index];
            let second = x[index + stride];
            x[index + stride] = cosine * second + sine * first;
            x[index] = cosine * first + negative * second;
        }
    }
}

/// Scales a decoded pulse vector to unit norm times `gain`.
pub fn normalise_residual(y: &[i32], x: &mut [f32], norm: f32, gain: f32) {
    let scale = gain / norm.max(1e-15).sqrt();
    for (value, pulse) in x.iter_mut().zip(y) {
        *value = scale * *pulse as f32;
    }
}

/// Renormalises an arbitrary vector to unit norm times `gain`.
pub fn renormalise(x: &mut [f32], gain: f32) {
    let energy: f32 = x.iter().map(|value| value * value).sum();
    let scale = gain / (1e-15 + energy).sqrt();
    for value in x {
        *value *= scale;
    }
}

/// Collapse mask of the pulse vector, one bit per short block.
pub fn collapse_mask(y: &[i32], blocks: usize) -> u32 {
    if blocks <= 1 {
        return 1;
    }
    let width = y.len() / blocks;
    let mut mask = 0u32;
    for block in 0..blocks {
        let mut any = 0i32;
        for &value in &y[block * width..(block + 1) * width] {
            any |= value;
        }
        mask |= ((any != 0) as u32) << block;
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urow_agrees_with_the_definition() {
        // V(n, k) = U(n, k) + U(n, k + 1), from the small table of RFC 6716, Section 4.3.4.
        let table = [
            (2usize, 1usize, 4u32),
            (2, 2, 8),
            (3, 2, 18),
            (3, 3, 38),
            (4, 3, 88),
            (4, 4, 192),
            (5, 5, 1002),
            (6, 4, 912),
            (8, 8, 157_184),
        ];
        for (n, k, expected) in table {
            let mut u = vec![0u32; k + 2];
            assert_eq!(urow(n, k, &mut u), expected, "V({n}, {k})");
        }
    }

    #[test]
    fn pulse_counts_follow_the_pseudo_log() {
        assert_eq!(get_pulses(0), 0);
        assert_eq!(get_pulses(7), 7);
        assert_eq!(get_pulses(8), 8);
        assert_eq!(get_pulses(9), 9);
        assert_eq!(get_pulses(15), 15);
        assert_eq!(get_pulses(16), 16);
        assert_eq!(get_pulses(17), 18);
        assert_eq!(get_pulses(23), 30);
    }
}
