//! The paths of file versions 3.80 to 3.98: the bit-level Rice coding of versions before
//! 3.90, and the 32 bit predictors (3.80's with its long filters, 3.93's) that precede the
//! 64 bit one of 3.95. Each follows FFmpeg's `ape` decoder, wrapping arithmetic and stale
//! state included, so the output stays bit identical to it on damaged frames too.

use crate::{HISTORY_SIZE, PREDICTOR_SIZE, Rice, X_DELAY_A, X_DELAY_B, Y_DELAY_A, Y_DELAY_B};

/// FFmpeg's `AVERROR_INVALIDDATA`, which some of its value decoders store as a sample.
pub(crate) const INVALID_SAMPLE: i32 = -0x4144_4e49;

/// Inverse sign of a 32 bit value: -1 for positive, 1 for negative, 0 for zero.
fn apesign(value: i32) -> i32 {
    i32::from(value < 0) - i32::from(value > 0)
}

/// Rice code to signed residual.
pub(crate) fn to_signed(x: u32) -> i32 {
    ((x >> 1) ^ (x & 1).wrapping_sub(1)).wrapping_add(1) as i32
}

/// MSB-first bit reader with FFmpeg's checked semantics: bits past the end read as zero
/// and the position stops eight bits past it.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    index: usize,
    size: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            index: 0,
            size: data.len() * 8,
        }
    }

    pub(crate) fn left(&self) -> i64 {
        self.size as i64 - self.index as i64
    }

    /// Moves by `bits`, clamped to the start and to eight bits past the end.
    pub(crate) fn skip(&mut self, bits: i32) {
        let target = (self.index as i64 + i64::from(bits)).clamp(0, self.size as i64 + 8);
        self.index = target as usize;
    }

    fn peek32(&self) -> u32 {
        let byte = self.index / 8;
        let mut window = 0u64;
        for k in 0..8 {
            window = (window << 8) | u64::from(self.data.get(byte + k).copied().unwrap_or(0));
        }
        (window << (self.index % 8) >> 32) as u32
    }

    /// Reads `count` (at most 32) bits.
    pub(crate) fn read(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let value = self.peek32() >> (32 - count);
        self.index = (self.index + count as usize).min(self.size + 8);
        value
    }

    /// Zero bits before a one, at most as many as are left; the one is consumed.
    fn unary(&mut self) -> u32 {
        let limit = self.left();
        let mut count = 0i64;
        while count < limit {
            let zeros = i64::from(self.peek32().leading_zeros());
            if zeros >= limit - count {
                self.index += (limit - count) as usize;
                return limit as u32;
            }
            if zeros < 32 {
                self.index += zeros as usize + 1;
                return (count + zeros) as u32;
            }
            self.index += 32;
            count += 32;
        }
        count as u32
    }

    fn rice(&mut self, k: u32) -> u32 {
        let x = self.unary();
        if k == 0 {
            return x;
        }
        x.wrapping_shl(k) | self.read(k)
    }
}

fn bit_length(value: u32) -> u32 {
    32 - value.leading_zeros()
}

/// One channel of a version 3.80 to 3.85 frame: Rice codes whose parameter follows the
/// running sum of the last 64 values. Sets `error` when the data runs out; a parameter out
/// of range stops early and leaves the values decoded so far unsigned, as in FFmpeg.
pub(crate) fn decode_array_0000(bits: &mut Bits, out: &mut [i32], error: &mut bool) {
    let n = out.len();
    let mut raw = vec![0u32; n];
    let finish = |raw: &[u32], out: &mut [i32], signed: bool| {
        for (o, &x) in out.iter_mut().zip(raw) {
            *o = if signed { to_signed(x) } else { x as i32 };
        }
    };
    let mut ksum = 0u32;
    let mut i = 0;
    while i < n.min(5) {
        raw[i] = bits.rice(10);
        ksum = ksum.wrapping_add(raw[i]);
        i += 1;
    }
    if n <= 5 {
        return finish(&raw, out, true);
    }
    let mut k = bit_length(ksum / 10);
    if k >= 24 {
        return finish(&raw, out, false);
    }
    while i < n.min(64) {
        raw[i] = bits.rice(k);
        ksum = ksum.wrapping_add(raw[i]);
        k = bit_length(ksum / ((i as u32 + 1) * 2));
        if k >= 24 {
            return finish(&raw, out, false);
        }
        i += 1;
    }
    if n <= 64 {
        return finish(&raw, out, true);
    }
    k = bit_length(ksum >> 7);
    // FFmpeg shifts an int here; x86 masks the count, as wrapping_shl does.
    let mut max = 1u32.wrapping_shl(k + 7);
    let mut min = if k != 0 { 1u32.wrapping_shl(k + 6) } else { 0 };
    while i < n {
        if bits.left() < 1 {
            *error = true;
            return finish(&raw, out, false);
        }
        raw[i] = bits.rice(k);
        ksum = ksum.wrapping_add(raw[i].wrapping_sub(raw[i - 64]));
        while ksum < min {
            k -= 1;
            min = if k != 0 { min >> 1 } else { 0 };
            max >>= 1;
        }
        while ksum >= max {
            k += 1;
            if k > 24 {
                return finish(&raw, out, false);
            }
            max <<= 1;
            min = if min != 0 { min << 1 } else { 128 };
        }
        i += 1;
    }
    finish(&raw, out, true)
}

/// One value of a version 3.86 to 3.89 frame. Version 3.89 folds long unary prefixes into
/// the Rice parameter.
pub(crate) fn decode_value_3860(
    bits: &mut Bits,
    rice: &mut Rice,
    version: u16,
    error: &mut bool,
) -> i32 {
    let mut overflow = bits.unary();
    if version > 3880 && overflow >= 16 {
        rice.k = rice.k.wrapping_add((overflow / 16).wrapping_mul(4));
        overflow %= 16;
    }
    let x = if rice.k == 0 {
        overflow
    } else if rice.k <= 25 {
        overflow
            .wrapping_shl(rice.k)
            .wrapping_add(bits.read(rice.k))
    } else {
        *error = true;
        return INVALID_SAMPLE;
    };
    rice.ksum = rice
        .ksum
        .wrapping_add(x.wrapping_sub(rice.ksum.wrapping_add(8) >> 4));
    let limit = if rice.k != 0 { 1u32 << (rice.k + 4) } else { 0 };
    if rice.ksum < limit {
        rice.k -= 1;
    } else if rice.ksum >= 1 << (rice.k + 5) && rice.k < 24 {
        rice.k += 1;
    }
    to_signed(x)
}

/// FFmpeg's 32 bit predictor of versions 3.80 to 3.94.
pub(crate) struct Predictor32 {
    history: [i32; HISTORY_SIZE + PREDICTOR_SIZE],
    pos: usize,
    sample_pos: u32,
    last_a: [i32; 2],
    filter_a: [i32; 2],
    filter_b: [i32; 2],
    coeffs_a: [[u32; 4]; 2],
    coeffs_b: [[u32; 5]; 2],
}

impl Predictor32 {
    pub(crate) fn new(version: u16, compression: u16) -> Self {
        let (coeffs_a, coeffs_b) = if version >= 3930 {
            ([360i32, 317, -109, 98].map(|c| c as u32), [0; 5])
        } else if compression == 1000 {
            ([375, 0, 0, 0], [0; 5])
        } else {
            ([64, 115, 64, 0], [740, 0, 0, 0, 0])
        };
        Self {
            history: [0; HISTORY_SIZE + PREDICTOR_SIZE],
            pos: 0,
            sample_pos: 0,
            last_a: [0; 2],
            filter_a: [0; 2],
            filter_b: [0; 2],
            coeffs_a: [coeffs_a; 2],
            coeffs_b: [coeffs_b; 2],
        }
    }

    fn advance(&mut self) {
        self.sample_pos = self.sample_pos.wrapping_add(1);
        self.pos += 1;
        if self.pos == HISTORY_SIZE {
            self.history
                .copy_within(HISTORY_SIZE..HISTORY_SIZE + PREDICTOR_SIZE, 0);
            self.pos = 0;
        }
    }

    /// Fast (level 1000) prediction of versions before 3.93: one adaptive coefficient on a
    /// second order extrapolation.
    fn fast(&mut self, decoded: i32, filter: usize, delay_a: usize) -> i32 {
        let at = self.pos + delay_a;
        self.history[at] = self.last_a[filter];
        if self.sample_pos < 3 {
            self.last_a[filter] = decoded;
            self.filter_a[filter] = decoded;
            return decoded;
        }
        let prediction = self.history[at]
            .wrapping_mul(2)
            .wrapping_sub(self.history[at - 1]);
        let scaled = (prediction as u32).wrapping_mul(self.coeffs_a[filter][0]) as i32 >> 9;
        self.last_a[filter] = decoded.wrapping_add(scaled);
        let coeff = &mut self.coeffs_a[filter][0];
        *coeff = if (decoded ^ prediction) > 0 {
            coeff.wrapping_add(1)
        } else {
            coeff.wrapping_sub(1)
        };
        self.filter_a[filter] = self.filter_a[filter].wrapping_add(self.last_a[filter]);
        self.filter_a[filter]
    }

    /// Normal and higher levels of versions before 3.93: three coefficients on the last
    /// outputs and two on the other stage's filtered values.
    #[allow(clippy::too_many_arguments)]
    fn stage_3800(
        &mut self,
        decoded: i32,
        filter: usize,
        delay_a: usize,
        delay_b: usize,
        start: u32,
        shift: u32,
    ) -> i32 {
        let (a, b) = (self.pos + delay_a, self.pos + delay_b);
        let h = &mut self.history;
        h[a] = self.last_a[filter];
        h[b] = self.filter_b[filter];
        if self.sample_pos < start {
            let prediction = decoded.wrapping_add(self.filter_a[filter]);
            self.last_a[filter] = decoded;
            self.filter_b[filter] = decoded;
            self.filter_a[filter] = prediction;
            return prediction;
        }
        let d2 = h[a];
        let d1 = h[a].wrapping_sub(h[a - 1]).wrapping_mul(2);
        let d0 = h[a].wrapping_add(h[a - 2].wrapping_sub(h[a - 1]).wrapping_mul(8));
        let d3 = h[b].wrapping_mul(2).wrapping_sub(h[b - 1]);
        let d4 = h[b];
        // +step for a negative input, -step otherwise, times the sign.
        let signed_step = |value: i32, step: i32, sign: i32| {
            (if value < 0 { step } else { -step }).wrapping_mul(sign) as u32
        };

        let ca = &mut self.coeffs_a[filter];
        let prediction_a = (d0 as u32)
            .wrapping_mul(ca[0])
            .wrapping_add((d1 as u32).wrapping_mul(ca[1]))
            .wrapping_add((d2 as u32).wrapping_mul(ca[2])) as i32;
        let sign = apesign(decoded);
        ca[0] = ca[0].wrapping_add(signed_step(d0, 1, sign));
        ca[1] = ca[1].wrapping_add(signed_step(d1, 4, sign));
        ca[2] = ca[2].wrapping_add(signed_step(d2, 4, sign));

        let cb = &mut self.coeffs_b[filter];
        let prediction_b = (d3 as u32)
            .wrapping_mul(cb[0])
            .wrapping_sub((d4 as u32).wrapping_mul(cb[1])) as i32;
        let last = decoded.wrapping_add(prediction_a >> 11);
        let sign = apesign(last);
        cb[0] = cb[0].wrapping_add(signed_step(d3, 2, sign));
        cb[1] = cb[1].wrapping_sub(signed_step(d4, 1, sign));

        self.last_a[filter] = last;
        self.filter_b[filter] = last.wrapping_add(prediction_b >> shift);
        self.filter_a[filter] = self.filter_b[filter]
            .wrapping_add((self.filter_a[filter] as u32).wrapping_mul(31) as i32 >> 5);
        self.filter_a[filter]
    }

    /// Versions 3.93 and 3.94: four coefficients on the last output and its differences.
    fn stage_3930(&mut self, decoded: i32, filter: usize, delay_a: usize) -> i32 {
        let a = self.pos + delay_a;
        let h = &mut self.history;
        h[a] = self.last_a[filter];
        let d = [
            h[a],
            h[a].wrapping_sub(h[a - 1]),
            h[a - 1].wrapping_sub(h[a - 2]),
            h[a - 2].wrapping_sub(h[a - 3]),
        ];
        let coeffs = &mut self.coeffs_a[filter];
        let prediction = d.iter().zip(coeffs.iter()).fold(0u32, |sum, (&d, &c)| {
            sum.wrapping_add((d as u32).wrapping_mul(c))
        }) as i32;
        self.last_a[filter] = decoded.wrapping_add(prediction >> 9);
        self.filter_a[filter] = self.last_a[filter]
            .wrapping_add((self.filter_a[filter] as u32).wrapping_mul(31) as i32 >> 5);
        let sign = apesign(decoded);
        for (c, &d) in coeffs.iter_mut().zip(&d) {
            let step = if d < 0 { 1 } else { -1 };
            *c = c.wrapping_add((step * sign) as u32);
        }
        self.filter_a[filter]
    }

    /// Version 3.80 to 3.92 prediction of a whole mono frame, long filters first.
    pub(crate) fn mono_3800(&mut self, version: u16, compression: u16, d0: &mut [i32]) {
        let (start, shift) = long_filters(version, compression, d0);
        for value in d0 {
            *value = if compression == 1000 {
                self.fast(*value, 0, Y_DELAY_A)
            } else {
                self.stage_3800(*value, 0, Y_DELAY_A, Y_DELAY_B, start, shift)
            };
            self.advance();
        }
    }

    /// Version 3.80 to 3.92 prediction of a whole stereo frame. The first stage takes the
    /// second channel's residuals and the second stage the first's.
    pub(crate) fn stereo_3800(
        &mut self,
        version: u16,
        compression: u16,
        d0: &mut [i32],
        d1: &mut [i32],
    ) {
        let (start, shift) = long_filters(version, compression, d0);
        long_filters(version, compression, d1);
        for (x, y) in d0.iter_mut().zip(d1.iter_mut()) {
            let (input_x, input_y) = (*x, *y);
            if compression == 1000 {
                *x = self.fast(input_y, 0, Y_DELAY_A);
                *y = self.fast(input_x, 1, X_DELAY_A);
            } else {
                *x = self.stage_3800(input_y, 0, Y_DELAY_A, Y_DELAY_B, start, shift);
                *y = self.stage_3800(input_x, 1, X_DELAY_A, X_DELAY_B, start, shift);
            }
            self.advance();
        }
    }

    pub(crate) fn mono_3930(&mut self, d0: &mut [i32]) {
        for value in d0 {
            *value = self.stage_3930(*value, 0, Y_DELAY_A);
            self.advance();
        }
    }

    /// As for version 3.80, the channels cross between the stages.
    pub(crate) fn stereo_3930(&mut self, d0: &mut [i32], d1: &mut [i32]) {
        for (x, y) in d0.iter_mut().zip(d1.iter_mut()) {
            let (input_x, input_y) = (*x, *y);
            *x = self.stage_3930(input_y, 0, Y_DELAY_A);
            *y = self.stage_3930(input_x, 1, X_DELAY_A);
            self.advance();
        }
    }
}

/// The long filters of high and extra high levels before version 3.93, in place on one
/// channel; returns the predictor's warm-up length and shift.
fn long_filters(version: u16, compression: u16, data: &mut [i32]) -> (u32, u32) {
    match compression {
        3000 => {
            long_filter_high(data, 16, 9);
            (16, 10)
        }
        4000 => {
            let (order, shift, high_shift) = if version >= 3830 {
                (256, 11, 12)
            } else {
                (128, 10, 11)
            };
            if version >= 3830 && data.len() > order {
                long_filter_extra_high(&mut data[order..]);
            }
            long_filter_high(data, order, high_shift);
            (order as u32, shift)
        }
        _ => (4, 10),
    }
}

/// Sign-sign LMS over the previous `order` outputs, which start as the first inputs.
fn long_filter_high(data: &mut [i32], order: usize, shift: u32) {
    if order >= data.len() {
        return;
    }
    let mut coeffs = vec![0i32; order];
    for i in order..data.len() {
        let sign = apesign(data[i]);
        let mut dot = 0i32;
        for (c, &d) in coeffs.iter_mut().zip(&data[i - order..i]) {
            dot = dot.wrapping_add(d.wrapping_mul(*c));
            *c = c.wrapping_add(((d >> 31) | 1).wrapping_mul(sign));
        }
        data[i] = data[i].wrapping_sub(dot >> shift);
    }
}

/// Version 3.83's extra stage: eight coefficients over the previous eight inputs.
fn long_filter_extra_high(data: &mut [i32]) {
    let mut delay = [0i32; 8];
    let mut coeffs = [0u32; 8];
    for value in data {
        let sign = apesign(*value);
        let mut dot = 0u32;
        for (c, &d) in coeffs.iter_mut().zip(&delay) {
            dot = dot.wrapping_add((d as u32).wrapping_mul(*c));
            *c = c.wrapping_add(((d >> 31) | 1).wrapping_mul(sign) as u32);
        }
        delay.copy_within(0..7, 1);
        delay[0] = *value;
        *value = value.wrapping_sub(dot as i32 >> 9);
    }
}
