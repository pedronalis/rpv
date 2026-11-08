//! Coarse and fine band-energy decoding (RFC 6716, Section 4.3.2).
//!
//! The coarse pass predicts each band from the previous frame with a Laplace model, so the
//! prediction state is carried in `old_band_e`. The fine pass adds raw bits to the bands the
//! bit allocator selected, and a final pass spends whatever is left.

use super::tables::{E_PROB_MODEL, NB_EBANDS, SMALL_ENERGY_ICDF};
use crate::range::RangeDecoder;

const PRED_COEF: [f32; 4] = [
    29440.0 / 32768.0,
    26112.0 / 32768.0,
    21248.0 / 32768.0,
    16384.0 / 32768.0,
];
const BETA_COEF: [f32; 4] = [
    30147.0 / 32768.0,
    22282.0 / 32768.0,
    12124.0 / 32768.0,
    6554.0 / 32768.0,
];
const BETA_INTRA: f32 = 4915.0 / 32768.0;

fn laplace_frequency(frequency: u32, decay: u32) -> u32 {
    let total = 32768i64 - 32 - i64::from(frequency);
    ((total * (16384 - i64::from(decay))) >> 15) as u32
}

fn laplace_decode(decoder: &mut RangeDecoder<'_>, frequency: u32, decay: u32) -> i32 {
    let mut value = 0i32;
    let mut low = 0u32;
    let mut fs = frequency;
    let fm = decoder.decode(1 << 15);
    if fm >= fs {
        value += 1;
        low = fs;
        fs = laplace_frequency(fs, decay) + 1;
        while fs > 1 && fm >= low + 2 * fs {
            fs *= 2;
            low += fs;
            fs = (((fs - 2) as i64 * i64::from(decay)) >> 15) as u32 + 1;
            value += 1;
        }
        if fs <= 1 {
            let steps = (fm - low) >> 1;
            value += steps as i32;
            low += 2 * steps;
        }
        if fm < low + fs {
            value = -value;
        } else {
            low += fs;
        }
    }
    decoder.update(low, (low + fs).min(32768), 32768);
    value
}

/// Decodes the coarse energy of every band and channel, updating the prediction state.
pub fn unquant_coarse(
    decoder: &mut RangeDecoder<'_>,
    old_band_e: &mut [f32],
    start: usize,
    end: usize,
    intra: bool,
    channels: usize,
    lm: usize,
) {
    let model = &E_PROB_MODEL[lm][usize::from(intra)];
    let coefficient = if intra { 0.0 } else { PRED_COEF[lm] };
    let beta = if intra { BETA_INTRA } else { BETA_COEF[lm] };
    let budget = decoder.storage() * 8;
    let mut previous = [0.0f32; 2];
    for band in start..end {
        for (channel, previous_value) in previous.iter_mut().enumerate().take(channels) {
            let index = channel * NB_EBANDS + band;
            let tell = decoder.tell();
            let delta = if budget.saturating_sub(tell) >= 15 {
                let slot = 2 * band.min(20);
                laplace_decode(
                    decoder,
                    u32::from(model[slot]) << 7,
                    u32::from(model[slot + 1]) << 6,
                )
            } else if budget.saturating_sub(tell) >= 2 {
                let symbol = decoder.decode_icdf(&SMALL_ENERGY_ICDF, 2);
                ((symbol >> 1) as i32) ^ -((symbol & 1) as i32)
            } else if budget.saturating_sub(tell) >= 1 {
                -i32::from(decoder.decode_bit_logp(1))
            } else {
                -1
            };
            old_band_e[index] = old_band_e[index].max(-9.0);
            let prediction = coefficient * old_band_e[index] + *previous_value + delta as f32;
            old_band_e[index] = prediction;
            *previous_value += delta as f32 - beta * delta as f32;
        }
    }
}

/// Adds the fine energy bits selected by the allocator.
pub fn unquant_fine(
    decoder: &mut RangeDecoder<'_>,
    old_band_e: &mut [f32],
    fine_quant: &[i32],
    start: usize,
    end: usize,
    channels: usize,
) {
    for (band, &bits) in fine_quant.iter().enumerate().take(end).skip(start) {
        if bits <= 0 {
            continue;
        }
        for channel in 0..channels {
            let index = channel * NB_EBANDS + band;
            let value = decoder.decode_bits(bits as u32);
            let offset = (value as f32 + 0.5) / (1u32 << bits) as f32 - 0.5;
            old_band_e[index] += offset;
        }
    }
}

/// Spends the bits left after the PVQ pass on extra fine-energy bits.
pub fn unquant_final(
    decoder: &mut RangeDecoder<'_>,
    old_band_e: &mut [f32],
    fine_quant: &[i32],
    fine_priority: &[i32],
    mut bits_left: i32,
    start: usize,
    end: usize,
    channels: usize,
) {
    for priority in 0..2 {
        for band in start..end {
            if bits_left < channels as i32 {
                break;
            }
            if fine_quant[band] >= 8 || fine_priority[band] != priority {
                continue;
            }
            for channel in 0..channels {
                let index = channel * NB_EBANDS + band;
                let value = decoder.decode_bits(1);
                let offset = (value as f32 - 0.5) / (1u32 << (fine_quant[band] as u32 + 1)) as f32;
                old_band_e[index] += offset;
                bits_left -= 1;
            }
        }
    }
}
