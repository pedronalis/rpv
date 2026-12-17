//! CELT bit allocation (RFC 6716, Section 4.3.3).
//!
//! The allocator interpolates between the eleven fixed quality curves, applies the dynamic
//! boost and the trim, skips bands from the top until the budget fits, and splits what is
//! left into fine-energy and PVQ bits. Every quantity that the decoder must reproduce exactly
//! (the skip decisions, the intensity and dual-stereo flags) is read from the range decoder.

use super::pvq::get_pulses;
use super::tables::{
    BAND_ALLOCATION, BITRES, CACHE_BITS, CACHE_CAPS, CACHE_INDEX, EBANDS, LOG_N, MAX_FINE_BITS,
    NB_EBANDS,
};
use crate::range::RangeDecoder;

const LOG2_FRAC_TABLE: [i32; 24] = [
    0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37,
];
const ALLOC_STEPS: i32 = 6;
const LOG_MAX_PSEUDO: i32 = 6;
const FINE_OFFSET: i32 = 21;

pub struct Allocation {
    pub coded_bands: usize,
    pub intensity: usize,
    pub dual_stereo: bool,
    pub pulses: [i32; NB_EBANDS],
    pub fine_quant: [i32; NB_EBANDS],
    pub fine_priority: [i32; NB_EBANDS],
    pub balance: i32,
}

pub fn bits2pulses(band: usize, lm: i32, bits: i32) -> i32 {
    let index = CACHE_INDEX[((lm + 1) as usize) * NB_EBANDS + band] as usize;
    let cache = &CACHE_BITS[index..];
    let mut low = 0i32;
    let mut high = i32::from(cache[0]);
    let bits = bits - 1;
    for _ in 0..LOG_MAX_PSEUDO {
        let middle = (low + high + 1) >> 1;
        if i32::from(cache[middle as usize]) >= bits {
            high = middle;
        } else {
            low = middle;
        }
    }
    let below = if low == 0 {
        -1
    } else {
        i32::from(cache[low as usize])
    };
    if bits - below <= i32::from(cache[high as usize]) - bits {
        low
    } else {
        high
    }
}

pub fn pulses2bits(band: usize, lm: i32, pulses: i32) -> i32 {
    let index = CACHE_INDEX[((lm + 1) as usize) * NB_EBANDS + band] as usize;
    if pulses == 0 {
        0
    } else {
        i32::from(CACHE_BITS[index + pulses as usize]) + 1
    }
}

/// Maximum useful rate of every band, in eighths of a bit.
pub fn init_caps(cap: &mut [i32], lm: usize, channels: usize) {
    for band in 0..NB_EBANDS {
        let width = (EBANDS[band + 1] - EBANDS[band]) << lm;
        let offset = NB_EBANDS * (2 * lm + channels - 1) + band;
        cap[band] = (i32::from(CACHE_CAPS[offset]) + 64) * channels as i32 * width as i32 >> 2;
    }
}

fn interp_bits2pulses(
    decoder: &mut RangeDecoder<'_>,
    start: usize,
    end: usize,
    skip_start: usize,
    bits1: &[i32],
    bits2: &[i32],
    thresh: &[i32],
    cap: &[i32],
    mut total: i32,
    skip_rsv: i32,
    channels: usize,
    lm: usize,
    allocation: &mut Allocation,
    intensity_rsv: &mut i32,
    dual_stereo_rsv: &mut i32,
) -> usize {
    let floor = (channels as i32) << BITRES;
    let stereo = channels > 1;
    let log_m = (lm as i32) << BITRES;
    let mut low = 0i32;
    let mut high = 1 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let middle = (low + high) >> 1;
        let mut sum = 0i32;
        let mut done = false;
        for band in (start..end).rev() {
            let value = bits1[band] + ((middle * bits2[band]) >> ALLOC_STEPS);
            if value >= thresh[band] || done {
                done = true;
                sum += value.min(cap[band]);
            } else if value >= floor {
                sum += floor;
            }
        }
        if sum > total {
            high = middle;
        } else {
            low = middle;
        }
    }
    let mut sum = 0i32;
    let mut done = false;
    for band in (start..end).rev() {
        let mut value = bits1[band] + ((low * bits2[band]) >> ALLOC_STEPS);
        if value < thresh[band] && !done {
            value = if value >= floor { floor } else { 0 };
        } else {
            done = true;
        }
        value = value.min(cap[band]);
        allocation.pulses[band] = value;
        sum += value;
    }

    let mut coded_bands = end;
    loop {
        let band = coded_bands - 1;
        if band <= skip_start {
            total += skip_rsv;
            break;
        }
        let mut left = total - sum;
        let span = (EBANDS[coded_bands] - EBANDS[start]) as i32;
        let per_coefficient = left / span;
        left -= span * per_coefficient;
        let remainder = (left - (EBANDS[band] - EBANDS[start]) as i32).max(0);
        let width = (EBANDS[coded_bands] - EBANDS[band]) as i32;
        let mut band_bits = allocation.pulses[band] + per_coefficient * width + remainder;
        if band_bits >= thresh[band].max(floor + (1 << BITRES)) {
            if decoder.decode_bit_logp(1) {
                break;
            }
            sum += 1 << BITRES;
            band_bits -= 1 << BITRES;
        }
        sum -= allocation.pulses[band] + *intensity_rsv;
        if *intensity_rsv > 0 {
            *intensity_rsv = LOG2_FRAC_TABLE[band - start];
        }
        sum += *intensity_rsv;
        if band_bits >= floor {
            sum += floor;
            allocation.pulses[band] = floor;
        } else {
            allocation.pulses[band] = 0;
        }
        coded_bands -= 1;
    }

    if *intensity_rsv > 0 {
        allocation.intensity =
            start + decoder.decode_uint((coded_bands + 1 - start) as u32) as usize;
    } else {
        allocation.intensity = 0;
    }
    if allocation.intensity <= start {
        total += *dual_stereo_rsv;
        *dual_stereo_rsv = 0;
    }
    allocation.dual_stereo = if *dual_stereo_rsv > 0 {
        decoder.decode_bit_logp(1)
    } else {
        false
    };

    let mut left = total - sum;
    let span = (EBANDS[coded_bands] - EBANDS[start]) as i32;
    let per_coefficient = left / span;
    left -= span * per_coefficient;
    for band in start..coded_bands {
        allocation.pulses[band] += per_coefficient * (EBANDS[band + 1] - EBANDS[band]) as i32;
    }
    for band in start..coded_bands {
        let width = (EBANDS[band + 1] - EBANDS[band]) as i32;
        let extra = left.min(width);
        allocation.pulses[band] += extra;
        left -= extra;
    }

    let mut balance = 0i32;
    for band in start..coded_bands {
        let width = EBANDS[band + 1] - EBANDS[band];
        let bins = (width << lm) as i32;
        let bit = allocation.pulses[band] + balance;
        let excess;
        if bins > 1 {
            excess = (bit - cap[band]).max(0);
            allocation.pulses[band] = bit - excess;
            let den = channels as i32 * bins
                + i32::from(
                    channels == 2
                        && bins > 2
                        && !allocation.dual_stereo
                        && band < allocation.intensity,
                );
            let log_n = den * (LOG_N[band] + log_m);
            let mut offset = (log_n >> 1) - den * FINE_OFFSET;
            if bins == 2 {
                offset += den << BITRES >> 2;
            }
            if allocation.pulses[band] + offset < den * 2 << BITRES {
                offset += log_n >> 2;
            } else if allocation.pulses[band] + offset < den * 3 << BITRES {
                offset += log_n >> 3;
            }
            let mut fine = (allocation.pulses[band] + offset + (den << (BITRES - 1))).max(0);
            fine = (fine / den) >> BITRES;
            if channels as i32 * fine > (allocation.pulses[band] >> BITRES) {
                fine = allocation.pulses[band] >> i32::from(stereo) >> BITRES;
            }
            fine = fine.min(MAX_FINE_BITS);
            allocation.fine_quant[band] = fine;
            allocation.fine_priority[band] =
                i32::from(fine * (den << BITRES) >= allocation.pulses[band] + offset);
            allocation.pulses[band] -= channels as i32 * fine << BITRES;
        } else {
            excess = (bit - ((channels as i32) << BITRES)).max(0);
            allocation.pulses[band] = bit - excess;
            allocation.fine_quant[band] = 0;
            allocation.fine_priority[band] = 1;
        }
        // The excess that is not turned into fine bits is rebalanced in the next band.
        if excess > 0 {
            let extra_fine = (excess >> (i32::from(stereo) + BITRES))
                .min(MAX_FINE_BITS - allocation.fine_quant[band]);
            allocation.fine_quant[band] += extra_fine;
            let extra_bits = extra_fine * (channels as i32) << BITRES;
            allocation.fine_priority[band] = i32::from(extra_bits >= excess - balance);
            balance = excess - extra_bits;
        } else {
            balance = 0;
        }
    }
    for band in coded_bands..end {
        allocation.fine_quant[band] = allocation.pulses[band] >> i32::from(stereo) >> BITRES;
        allocation.pulses[band] = 0;
        allocation.fine_priority[band] = i32::from(allocation.fine_quant[band] < 1);
    }
    allocation.balance = balance;
    coded_bands
}

#[allow(clippy::too_many_arguments)]
pub fn compute(
    decoder: &mut RangeDecoder<'_>,
    start: usize,
    end: usize,
    offsets: &[i32],
    cap: &[i32],
    alloc_trim: i32,
    total: i32,
    channels: usize,
    lm: usize,
) -> Allocation {
    let mut allocation = Allocation {
        coded_bands: end,
        intensity: 0,
        dual_stereo: false,
        pulses: [0; NB_EBANDS],
        fine_quant: [0; NB_EBANDS],
        fine_priority: [0; NB_EBANDS],
        balance: 0,
    };
    let total = total.max(0);
    let mut skip_start = start;
    let skip_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
    let mut total = total - skip_rsv;
    let mut intensity_rsv = 0;
    let mut dual_stereo_rsv = 0;
    if channels == 2 {
        intensity_rsv = LOG2_FRAC_TABLE[end - start];
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_stereo_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
            total -= dual_stereo_rsv;
        }
    }
    let mut thresh = [0i32; NB_EBANDS];
    let mut trim_offset = [0i32; NB_EBANDS];
    for band in start..end {
        thresh[band] = ((channels as i32) << BITRES)
            .max((3 * (EBANDS[band + 1] - EBANDS[band]) as i32) << lm << BITRES >> 4);
        trim_offset[band] = (channels as i32)
            * (EBANDS[band + 1] - EBANDS[band]) as i32
            * (alloc_trim - 5 - lm as i32)
            * (end - band - 1) as i32
            * (1i32 << (lm as i32 + BITRES))
            >> 6;
        if (EBANDS[band + 1] - EBANDS[band]) << lm == 1 {
            trim_offset[band] -= (channels as i32) << BITRES;
        }
    }
    let mut low = 1i32;
    let mut high = BAND_ALLOCATION.len() as i32 - 1;
    while low <= high {
        let middle = (low + high) >> 1;
        let mut sum = 0i32;
        let mut done = false;
        for band in (start..end).rev() {
            let width = EBANDS[band + 1] - EBANDS[band];
            let mut bits = (channels as i32)
                * width as i32
                * i32::from(BAND_ALLOCATION[middle as usize][band])
                << lm
                >> 2;
            if bits > 0 {
                bits = (bits + trim_offset[band]).max(0);
            }
            bits += offsets[band];
            if bits >= thresh[band] || done {
                done = true;
                sum += bits.min(cap[band]);
            } else if bits >= (channels as i32) << BITRES {
                sum += (channels as i32) << BITRES;
            }
        }
        if sum > total {
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    let high = low;
    let low = low - 1;
    let mut bits1 = [0i32; NB_EBANDS];
    let mut bits2 = [0i32; NB_EBANDS];
    for band in start..end {
        let width = EBANDS[band + 1] - EBANDS[band];
        let mut first =
            (channels as i32) * width as i32 * i32::from(BAND_ALLOCATION[low as usize][band]) << lm
                >> 2;
        let mut second = if high as usize >= BAND_ALLOCATION.len() {
            cap[band]
        } else {
            (channels as i32) * width as i32 * i32::from(BAND_ALLOCATION[high as usize][band]) << lm
                >> 2
        };
        if first > 0 {
            first = (first + trim_offset[band]).max(0);
        }
        if second > 0 {
            second = (second + trim_offset[band]).max(0);
        }
        if low > 0 {
            first += offsets[band];
        }
        second += offsets[band];
        if offsets[band] > 0 {
            skip_start = band;
        }
        bits2[band] = (second - first).max(0);
        bits1[band] = first;
    }
    let coded_bands = interp_bits2pulses(
        decoder,
        start,
        end,
        skip_start,
        &bits1,
        &bits2,
        &thresh,
        cap,
        total,
        skip_rsv,
        channels,
        lm,
        &mut allocation,
        &mut intensity_rsv,
        &mut dual_stereo_rsv,
    );
    allocation.coded_bands = coded_bands;
    allocation
}

/// Converts a pseudo-log pulse count into a real pulse count.
pub fn pulse_count(index: i32) -> i32 {
    get_pulses(index)
}
