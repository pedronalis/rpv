//! CELT band decoding: folding, PVQ, stereo split and the inverse transform preparation.
//!
//! The decoder works band by band from low to high frequency. A band either folds the
//! spectrum of an earlier band, decodes a pulse vector, or splits recursively into two bands
//! with an explicit angle. The order of those decisions is normative: every one of them reads
//! from the range decoder, so a mistake desynchronises the rest of the frame.

use super::allocation::{bits2pulses, pulses2bits};
use super::pvq::{
    collapse_mask, decode_pulses, exp_rotation, get_pulses, normalise_residual, renormalise,
};
use super::tables::{
    BITRES, CACHE_BITS, CACHE_INDEX, E_MEANS, EBANDS, LOG_N, NB_EBANDS, QTHETA_OFFSET,
    QTHETA_OFFSET_TWOPHASE,
};
use crate::range::RangeDecoder;

const ORDERY: [usize; 30] = [
    1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];

const BIT_INTERLEAVE: [u8; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
const BIT_DEINTERLEAVE: [u8; 16] = [
    0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF,
];

fn celt_exp2(value: f32) -> f32 {
    2.0f32.powf(value)
}

fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + (a as i16 as i32) * (b as i16 as i32)) >> 15
}

fn ilog(value: u32) -> i32 {
    (u32::BITS - value.leading_zeros()) as i32
}

fn bitexact_cos(x: i32) -> i32 {
    let x = x as i16 as i32;
    let x2 = (4096 + x * x) >> 13;
    let x2 = x2 as i16 as i32;
    let inner = frac_mul16(8277 + frac_mul16(-626, x2), x2);
    let value = (32767 - x2) + frac_mul16(-7651 + inner, x2);
    1 + value
}

fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ilog(icos as u32);
    let ls = ilog(isin as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932)
        - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

fn isqrt32(value: u32) -> u32 {
    if value == 0 {
        return 0;
    }
    let mut value = value;
    let mut guess = 0u32;
    let mut shift = (ilog(value) - 1) >> 1;
    let mut bit = 1u32 << shift;
    loop {
        let trial = ((guess << 1) + bit) << shift;
        if trial <= value {
            guess += bit;
            value -= trial;
        }
        bit >>= 1;
        if bit == 0 {
            break;
        }
        shift -= 1;
    }
    guess
}

fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let half = n0 >> 1;
    for i in 0..stride {
        for j in 0..half {
            let first = 0.70710678 * x[stride * 2 * j + i];
            let second = 0.70710678 * x[stride * (2 * j + 1) + i];
            x[stride * 2 * j + i] = first + second;
            x[stride * (2 * j + 1) + i] = first - second;
        }
    }
}

fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let length = n0 * stride;
    let mut temporary = vec![0.0f32; length];
    if hadamard {
        let order = &ORDERY[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                temporary[order[i] * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                temporary[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..length].copy_from_slice(&temporary);
}

fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let length = n0 * stride;
    let mut temporary = vec![0.0f32; length];
    if hadamard {
        let order = &ORDERY[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                temporary[j * stride + i] = x[order[i] * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                temporary[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..length].copy_from_slice(&temporary);
}

/// Reconstructs the MDCT spectrum from the normalised bands and their energies.
pub fn denormalise(
    x: &[f32],
    frequency: &mut [f32],
    band_log_e: &[f32],
    start: usize,
    end: usize,
    m: usize,
    silence: bool,
) {
    let n = frequency.len();
    let mut bound = m * EBANDS[end];
    let (start, end) = if silence {
        bound = 0;
        (0, 0)
    } else {
        (start, end)
    };
    for value in &mut frequency[..m * EBANDS[start]] {
        *value = 0.0;
    }
    let mut write = m * EBANDS[start];
    for band in start..end {
        let gain = celt_exp2((band_log_e[band] + E_MEANS[band]).min(32.0));
        for source in &x[m * EBANDS[band]..m * EBANDS[band + 1]] {
            frequency[write] = source * gain;
            write += 1;
        }
    }
    for value in &mut frequency[bound.min(n)..] {
        *value = 0.0;
    }
}

/// Fills collapsed short blocks with noise so that transients do not lose their energy.
#[allow(clippy::too_many_arguments)]
pub fn anti_collapse(
    x: &mut [f32],
    masks: &[u8],
    lm: usize,
    channels: usize,
    size: usize,
    start: usize,
    end: usize,
    log_e: &[f32],
    prev1: &[f32],
    prev2: &[f32],
    pulses: &[i32],
    mut seed: u32,
) {
    for band in start..end {
        let n0 = EBANDS[band + 1] - EBANDS[band];
        let depth = (1 + pulses[band]) / n0 as i32 >> lm;
        let threshold = 0.5 * celt_exp2(-0.125 * depth as f32);
        let sqrt_one = 1.0 / ((n0 << lm) as f32).sqrt();
        for channel in 0..channels {
            let mut first = prev1[channel * NB_EBANDS + band];
            let mut second = prev2[channel * NB_EBANDS + band];
            if channels == 1 {
                first = first.max(prev1[NB_EBANDS + band]);
                second = second.max(prev2[NB_EBANDS + band]);
            }
            let difference = (log_e[channel * NB_EBANDS + band] - first.min(second)).max(0.0);
            let mut ratio = 2.0 * celt_exp2(-difference);
            if lm == 3 {
                ratio *= 1.41421356;
            }
            ratio = (threshold.min(ratio) * sqrt_one).max(0.0);
            let offset = channel * size + (EBANDS[band] << lm);
            let mut renormalize = false;
            for block in 0..1 << lm {
                if masks[band * 2 + channel] & (1 << block) == 0 {
                    for j in 0..n0 {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        x[offset + (j << lm) + block] =
                            if seed & 0x8000 != 0 { ratio } else { -ratio };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise(&mut x[offset..offset + (n0 << lm)], 1.0);
            }
        }
    }
}

fn compute_qn(n: usize, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = (2 * n - 1) as i32;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2;
    qb = qb.min(b - pulse_cap - (4 << BITRES));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2[(qb & 0x7) as usize] >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

struct BandContext<'a, 'd> {
    decoder: &'a mut RangeDecoder<'d>,
    band: usize,
    intensity: usize,
    spread: i32,
    tf_change: i32,
    remaining_bits: i32,
    seed: u32,
}

struct Split {
    inv: bool,
    mid: i32,
    side: i32,
    delta: i32,
    theta: i32,
    cost: i32,
}

#[allow(clippy::too_many_arguments)]
fn compute_theta(
    context: &mut BandContext<'_, '_>,
    n: usize,
    b: &mut i32,
    blocks: usize,
    b0: usize,
    lm: i32,
    stereo: bool,
    fill: &mut i32,
) -> Split {
    let pulse_cap = LOG_N[context.band] + lm * (1 << BITRES);
    let offset = (pulse_cap >> 1)
        - if stereo && n == 2 {
            QTHETA_OFFSET_TWOPHASE
        } else {
            QTHETA_OFFSET
        };
    let mut qn = compute_qn(n, *b, offset, pulse_cap, stereo);
    if stereo && context.band >= context.intensity {
        qn = 1;
    }
    let before = context.decoder.tell_frac();
    let mut theta = 0i32;
    let mut inv = false;
    if qn != 1 {
        if stereo && n > 2 {
            let half = qn / 2;
            let p0 = 3;
            let total = p0 * (half + 1) + half;
            let frequency = context.decoder.decode(total as u32) as i32;
            let value = if frequency < (half + 1) * p0 {
                frequency / p0
            } else {
                half + 1 + (frequency - (half + 1) * p0)
            };
            let (low, high) = if value <= half {
                (p0 * value, p0 * (value + 1))
            } else {
                (
                    (value - 1 - half) + (half + 1) * p0,
                    (value - half) + (half + 1) * p0,
                )
            };
            context
                .decoder
                .update(low as u32, high as u32, total as u32);
            theta = value;
        } else if b0 > 1 || stereo {
            theta = context.decoder.decode_uint((qn + 1) as u32) as i32;
        } else {
            let half = qn >> 1;
            let total = ((half + 1) * (half + 1)) as u32;
            let frequency = context.decoder.decode(total);
            let (value, low, high);
            if (frequency as i32) < half * (half + 1) >> 1 {
                value = ((isqrt32(8 * frequency + 1) - 1) >> 1) as i32;
                let fs = value + 1;
                low = value * (value + 1) >> 1;
                high = low + fs;
            } else {
                value = (((2 * (qn + 1)) as u32 - isqrt32(8 * (total - frequency - 1) + 1)) >> 1)
                    as i32;
                let fs = qn + 1 - value;
                low = total as i32 - ((qn + 1 - value) * (qn + 2 - value) >> 1);
                high = low + fs;
            }
            context.decoder.update(low as u32, high as u32, total);
            theta = value;
        }
        theta = theta * 16384 / qn;
    } else if stereo {
        if *b > 2 << BITRES && context.remaining_bits > 2 << BITRES {
            inv = context.decoder.decode_bit_logp(2);
        }
        theta = 0;
    }
    let cost = context.decoder.tell_frac() as i32 - before as i32;
    *b -= cost;
    let (mid, side, delta);
    if theta == 0 {
        mid = 32767;
        side = 0;
        *fill &= (1 << blocks) - 1;
        delta = -16384;
    } else if theta == 16384 {
        mid = 0;
        side = 32767;
        *fill &= ((1 << blocks) - 1) << blocks;
        delta = 16384;
    } else {
        mid = bitexact_cos(theta);
        side = bitexact_cos(16384 - theta);
        delta = frac_mul16(((n - 1) << 7) as i32, bitexact_log2tan(side, mid));
    }
    Split {
        inv,
        mid,
        side,
        delta,
        theta,
        cost,
    }
}

fn quant_band_n1(
    context: &mut BandContext<'_, '_>,
    x: &mut [f32],
    y: Option<&mut [f32]>,
    lowband_out: Option<&mut [f32]>,
) -> u32 {
    let mut sign = false;
    if context.remaining_bits >= 1 << BITRES {
        sign = context.decoder.decode_bits(1) != 0;
        context.remaining_bits -= 1 << BITRES;
    }
    x[0] = if sign { -1.0 } else { 1.0 };
    if let Some(y) = y {
        let mut side_sign = false;
        if context.remaining_bits >= 1 << BITRES {
            side_sign = context.decoder.decode_bits(1) != 0;
            context.remaining_bits -= 1 << BITRES;
        }
        y[0] = if side_sign { -1.0 } else { 1.0 };
    }
    if let Some(out) = lowband_out {
        out[0] = x[0];
    }
    1
}

fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32) {
    let mut cross = 0.0f32;
    let mut side_energy = 0.0f32;
    for (left, right) in x.iter().zip(y.iter()) {
        cross += *right * *left;
        side_energy += *right * *right;
    }
    let cross = cross * mid;
    let mid_squared = mid * mid;
    let left_energy = mid_squared + side_energy - 2.0 * cross;
    let right_energy = mid_squared + side_energy + 2.0 * cross;
    if right_energy < 6e-4 || left_energy < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let left_gain = 1.0 / left_energy.sqrt();
    let right_gain = 1.0 / right_energy.sqrt();
    for (left, right) in x.iter_mut().zip(y.iter_mut()) {
        let mid_value = mid * *left;
        let side_value = *right;
        *left = left_gain * (mid_value - side_value);
        *right = right_gain * (mid_value + side_value);
    }
}

#[allow(clippy::too_many_arguments)]
fn quant_partition(
    context: &mut BandContext<'_, '_>,
    x: &mut [f32],
    n: usize,
    mut b: i32,
    mut blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    gain: f32,
    mut fill: i32,
) -> u32 {
    let b0 = blocks;
    let cache_index = CACHE_INDEX[((lm + 1) as usize) * NB_EBANDS + context.band] as usize;
    let pulse_limit = i32::from(CACHE_BITS[cache_index + CACHE_BITS[cache_index] as usize]);
    if lm != -1 && b > pulse_limit + 12 && n > 2 {
        let half = n >> 1;
        let (first, second) = x.split_at_mut(half);
        let lm = lm - 1;
        if blocks == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        blocks = (blocks + 1) >> 1;
        let split = compute_theta(context, half, &mut b, blocks, b0, lm, false, &mut fill);
        let mid = split.mid as f32 / 32768.0;
        let side = split.side as f32 / 32768.0;
        let mut delta = split.delta;
        if b0 > 1 && split.theta & 0x3fff != 0 {
            if split.theta > 8192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = (delta + (((half as i32) << BITRES) >> (5 - lm))).min(0);
            }
        }
        let mbits = (b.min((b - delta) / 2)).max(0);
        let mut sbits = b - mbits;
        context.remaining_bits -= split.cost;
        let rebalance_start = context.remaining_bits;
        let lowband2 = lowband.map(|band| &band[half..]);
        if mbits >= sbits {
            let mut cm = quant_partition(
                context,
                first,
                half,
                mbits,
                blocks,
                lowband,
                lm,
                gain * mid,
                fill,
            );
            let rebalance = mbits - (rebalance_start - context.remaining_bits);
            if rebalance > 3 << BITRES && split.theta != 0 {
                sbits += rebalance - (3 << BITRES);
            }
            cm |= quant_partition(
                context,
                second,
                half,
                sbits,
                blocks,
                lowband2,
                lm,
                gain * side,
                fill >> blocks,
            ) << (b0 >> 1);
            cm
        } else {
            let mut cm = quant_partition(
                context,
                second,
                half,
                sbits,
                blocks,
                lowband2,
                lm,
                gain * side,
                fill >> blocks,
            ) << (b0 >> 1);
            let rebalance = sbits - (rebalance_start - context.remaining_bits);
            let mut mbits = mbits;
            if rebalance > 3 << BITRES && split.theta != 16384 {
                mbits += rebalance - (3 << BITRES);
            }
            cm |= quant_partition(
                context,
                first,
                half,
                mbits,
                blocks,
                lowband,
                lm,
                gain * mid,
                fill,
            );
            cm
        }
    } else {
        let mut q = bits2pulses(context.band, lm, b);
        let mut current = pulses2bits(context.band, lm, q);
        context.remaining_bits -= current;
        while context.remaining_bits < 0 && q > 0 {
            context.remaining_bits += current;
            q -= 1;
            current = pulses2bits(context.band, lm, q);
            context.remaining_bits -= current;
        }
        if q != 0 {
            let pulses = get_pulses(q);
            let mut vector = vec![0i32; n];
            let norm = decode_pulses(context.decoder, &mut vector, n, pulses as usize);
            normalise_residual(&vector, x, norm, gain);
            exp_rotation(x, -1, blocks, pulses as usize, context.spread);
            collapse_mask(&vector, blocks)
        } else {
            let mask = (1u32 << blocks) - 1;
            fill &= mask as i32;
            if fill == 0 {
                x.fill(0.0);
                0
            } else {
                let result = if let Some(lowband) = lowband {
                    for (value, source) in x.iter_mut().zip(lowband) {
                        context.seed = context
                            .seed
                            .wrapping_mul(1_664_525)
                            .wrapping_add(1_013_904_223);
                        let noise = if context.seed & 0x8000 != 0 {
                            1.0 / 256.0
                        } else {
                            -1.0 / 256.0
                        };
                        *value = source + noise;
                    }
                    fill as u32
                } else {
                    for value in x.iter_mut() {
                        context.seed = context
                            .seed
                            .wrapping_mul(1_664_525)
                            .wrapping_add(1_013_904_223);
                        *value = (context.seed as i32 >> 20) as f32;
                    }
                    mask
                };
                renormalise(x, gain);
                result
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn quant_band(
    context: &mut BandContext<'_, '_>,
    x: &mut [f32],
    n: usize,
    b: i32,
    mut blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    gain: f32,
    mut fill: i32,
) -> u32 {
    let n0 = n;
    let mut n_b = n;
    let b0 = blocks;
    let long_blocks = b0 == 1;
    n_b /= blocks;
    if n == 1 {
        return quant_band_n1(context, x, None, lowband_out);
    }
    let mut lowband = lowband.map(|band| band.to_vec());
    let mut tf_change = context.tf_change;
    let mut recombine = 0usize;
    if tf_change > 0 {
        recombine = tf_change as usize;
    }
    for k in 0..recombine {
        haar1(x, n >> k, 1 << k);
        if let Some(band) = lowband.as_mut() {
            haar1(band, n >> k, 1 << k);
        }
        fill = BIT_INTERLEAVE[(fill & 0xF) as usize] as i32
            | (BIT_INTERLEAVE[((fill >> 4) & 0xF) as usize] as i32) << 2;
    }
    blocks >>= recombine;
    n_b <<= recombine;
    let mut time_divide = 0usize;
    while n_b.is_multiple_of(2) && tf_change < 0 {
        haar1(x, n_b, blocks);
        if let Some(band) = lowband.as_mut() {
            haar1(band, n_b, blocks);
        }
        fill |= fill << blocks;
        blocks <<= 1;
        n_b >>= 1;
        time_divide += 1;
        tf_change += 1;
    }
    let b0 = blocks;
    let n_b0 = n_b;
    if b0 > 1 {
        deinterleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
        if let Some(band) = lowband.as_mut() {
            deinterleave_hadamard(band, n_b >> recombine, b0 << recombine, long_blocks);
        }
    }
    let mut cm = quant_partition(context, x, n, b, blocks, lowband.as_deref(), lm, gain, fill);
    if b0 > 1 {
        interleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
    }
    let mut n_b = n_b0;
    let mut blocks = b0;
    for _ in 0..time_divide {
        blocks >>= 1;
        n_b <<= 1;
        cm |= cm >> blocks;
        haar1(x, n_b, blocks);
    }
    for k in 0..recombine {
        cm = BIT_DEINTERLEAVE[(cm & 0xF) as usize] as u32;
        haar1(x, n0 >> k, 1 << k);
    }
    blocks <<= recombine;
    if let Some(out) = lowband_out {
        let scale = (n0 as f32).sqrt();
        for (value, source) in out.iter_mut().zip(x.iter()) {
            *value = scale * *source;
        }
    }
    cm & ((1u32 << blocks) - 1)
}

#[allow(clippy::too_many_arguments)]
fn quant_band_stereo(
    context: &mut BandContext<'_, '_>,
    x: &mut [f32],
    y: &mut [f32],
    n: usize,
    mut b: i32,
    blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    mut fill: i32,
) -> u32 {
    if n == 1 {
        return quant_band_n1(context, x, Some(y), lowband_out);
    }
    let original_fill = fill;
    let split = compute_theta(context, n, &mut b, blocks, blocks, lm, true, &mut fill);
    let mid = split.mid as f32 / 32768.0;
    let side = split.side as f32 / 32768.0;
    if n == 2 {
        let mut mbits = b;
        let mut sbits = 0;
        if split.theta != 0 && split.theta != 16384 {
            sbits = 1 << BITRES;
        }
        mbits -= sbits;
        let swapped = split.theta > 8192;
        context.remaining_bits -= split.cost + sbits;
        let mut sign = 0i32;
        if sbits != 0 {
            sign = context.decoder.decode_bits(1) as i32;
        }
        sign = 1 - 2 * sign;
        let cm;
        if swapped {
            cm = quant_band(
                context,
                y,
                n,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                original_fill,
            );
            x[0] = -(sign as f32) * y[1];
            x[1] = (sign as f32) * y[0];
        } else {
            cm = quant_band(
                context,
                x,
                n,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                original_fill,
            );
            y[0] = -(sign as f32) * x[1];
            y[1] = (sign as f32) * x[0];
        }
        for index in 0..2 {
            x[index] *= mid;
            y[index] *= side;
        }
        for index in 0..2 {
            let value = x[index];
            x[index] = value - y[index];
            y[index] += value;
        }
        if split.inv {
            for value in y.iter_mut() {
                *value = -*value;
            }
        }
        return cm;
    }
    let mbits = (b.min((b - split.delta) / 2)).max(0);
    let mut sbits = b - mbits;
    context.remaining_bits -= split.cost;
    let rebalance_start = context.remaining_bits;
    let mut cm;
    if mbits >= sbits {
        cm = quant_band(
            context,
            x,
            n,
            mbits,
            blocks,
            lowband,
            lm,
            lowband_out,
            1.0,
            fill,
        );
        let rebalance = mbits - (rebalance_start - context.remaining_bits);
        if rebalance > 3 << BITRES && split.theta != 0 {
            sbits += rebalance - (3 << BITRES);
        }
        cm |= quant_band(
            context,
            y,
            n,
            sbits,
            blocks,
            None,
            lm,
            None,
            side,
            fill >> blocks,
        );
    } else {
        cm = quant_band(
            context,
            y,
            n,
            sbits,
            blocks,
            None,
            lm,
            None,
            side,
            fill >> blocks,
        );
        let rebalance = sbits - (rebalance_start - context.remaining_bits);
        let mut mbits = mbits;
        if rebalance > 3 << BITRES && split.theta != 16384 {
            mbits += rebalance - (3 << BITRES);
        }
        cm |= quant_band(
            context,
            x,
            n,
            mbits,
            blocks,
            lowband,
            lm,
            lowband_out,
            1.0,
            fill,
        );
    }
    stereo_merge(x, y, mid);
    if split.inv {
        for value in y.iter_mut() {
            *value = -*value;
        }
    }
    cm
}

/// Decodes every coded band of one frame.
#[allow(clippy::too_many_arguments)]
pub fn quant_all_bands(
    decoder: &mut RangeDecoder<'_>,
    start: usize,
    end: usize,
    x: &mut [f32],
    mut y: Option<&mut [f32]>,
    masks: &mut [u8],
    pulses: &[i32],
    short_blocks: bool,
    spread: i32,
    mut dual_stereo: bool,
    intensity: usize,
    tf_res: &[i32],
    total_bits: i32,
    mut balance: i32,
    lm: usize,
    coded_bands: usize,
    seed: &mut u32,
) {
    let m = 1usize << lm;
    let blocks = if short_blocks { m } else { 1 };
    let norm_offset = m * EBANDS[start];
    let norm_length = m * EBANDS[NB_EBANDS - 1] - norm_offset;
    let mut norm = vec![0.0f32; norm_length];
    let mut norm2 = vec![0.0f32; norm_length];
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let mut context = BandContext {
        decoder,
        band: start,
        intensity,
        spread,
        tf_change: 0,
        remaining_bits: 0,
        seed: *seed,
    };
    for band in start..end {
        context.band = band;
        let last = band == end - 1;
        let first = m * EBANDS[band];
        let last_bin = m * EBANDS[band + 1];
        let n = last_bin - first;
        let tell = context.decoder.tell_frac() as i32;
        if band != start {
            balance -= tell;
        }
        let remaining = total_bits - tell - 1;
        context.remaining_bits = remaining;
        let b = if band < coded_bands {
            let current = balance / (std::cmp::min(3, coded_bands - band) as i32);
            (remaining + 1).min(pulses[band] + current).clamp(0, 16383)
        } else {
            0
        };
        if (m * EBANDS[band] >= n + m * EBANDS[start] || band == start + 1)
            && (update_lowband || lowband_offset == 0)
        {
            lowband_offset = band;
        }
        let tf_change = tf_res[band];
        context.tf_change = tf_change;
        let (mut x_cm, mut y_cm);
        let mut lowband_effective = None;
        if lowband_offset != 0
            && (spread != super::tables::SPREAD_AGGRESSIVE || blocks > 1 || tf_change < 0)
        {
            let effective = (m * EBANDS[lowband_offset] - norm_offset).saturating_sub(n);
            lowband_effective = Some(effective);
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if m * EBANDS[fold_start] <= effective + norm_offset || fold_start == 0 {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            while fold_end + 1 < band && m * EBANDS[fold_end + 1] < effective + norm_offset + n {
                fold_end += 1;
            }
            x_cm = 0u32;
            y_cm = 0u32;
            for fold in fold_start..fold_end + 1 {
                x_cm |= u32::from(masks[fold * 2]);
                y_cm |= u32::from(masks[fold * 2 + 1]);
            }
        } else {
            x_cm = (1u32 << blocks) - 1;
            y_cm = x_cm;
        }
        if dual_stereo && band == intensity {
            dual_stereo = false;
            let length = m * EBANDS[band] - norm_offset;
            for index in 0..length {
                norm[index] = 0.5 * (norm[index] + norm2[index]);
            }
        }
        let lowband = lowband_effective.map(|offset| {
            let length = n.min(norm.len().saturating_sub(offset));
            &norm[offset..offset + length]
        });
        let lowband2 = lowband_effective.map(|offset| {
            let length = n.min(norm2.len().saturating_sub(offset));
            &norm2[offset..offset + length]
        });
        if dual_stereo {
            let mut out_x = vec![0.0f32; n];
            let mut out_y = vec![0.0f32; n];
            let y = y.as_deref_mut().expect("dual stereo needs two channels");
            x_cm = quant_band(
                &mut context,
                &mut x[first..last_bin],
                n,
                b / 2,
                blocks,
                lowband,
                lm as i32,
                if last { None } else { Some(&mut out_x) },
                1.0,
                x_cm as i32,
            );
            y_cm = quant_band(
                &mut context,
                &mut y[first..last_bin],
                n,
                b / 2,
                blocks,
                lowband2,
                lm as i32,
                if last { None } else { Some(&mut out_y) },
                1.0,
                y_cm as i32,
            );
            if !last {
                let offset = m * EBANDS[band] - norm_offset;
                norm[offset..offset + n].copy_from_slice(&out_x);
                norm2[offset..offset + n].copy_from_slice(&out_y);
            }
        } else if let Some(y) = y.as_deref_mut() {
            let mut out = vec![0.0f32; n];
            x_cm = quant_band_stereo(
                &mut context,
                &mut x[first..last_bin],
                &mut y[first..last_bin],
                n,
                b,
                blocks,
                lowband,
                lm as i32,
                if last { None } else { Some(&mut out) },
                (x_cm | y_cm) as i32,
            );
            y_cm = x_cm;
            if !last {
                let offset = m * EBANDS[band] - norm_offset;
                norm[offset..offset + n].copy_from_slice(&out);
            }
        } else {
            let mut out = vec![0.0f32; n];
            x_cm = quant_band(
                &mut context,
                &mut x[first..last_bin],
                n,
                b,
                blocks,
                lowband,
                lm as i32,
                if last { None } else { Some(&mut out) },
                1.0,
                (x_cm | y_cm) as i32,
            );
            y_cm = x_cm;
            if !last {
                let offset = m * EBANDS[band] - norm_offset;
                norm[offset..offset + n].copy_from_slice(&out);
            }
        }
        masks[band * 2] = x_cm as u8;
        masks[band * 2 + 1] = y_cm as u8;
        balance += pulses[band] + tell;
        update_lowband = b > ((n as i32) << BITRES);
    }
    *seed = context.seed;
}
