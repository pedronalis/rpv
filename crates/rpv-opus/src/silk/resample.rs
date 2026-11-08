//! SILK sample-rate conversion to the Opus API rate (RFC 6716, Section 4.2.9).
//!
//! SILK runs at 8, 12 or 16 kHz and Opus always exposes 48 kHz. The reference
//! decoder upsamples by two with the all-pass sections of the specification and
//! then interpolates with a 12-phase FIR. The arithmetic is kept integral so the
//! resampled samples match the reference exactly; only the final conversion to
//! float is approximate.

use super::tables::{SILK_RESAMPLER_FRAC_FIR_12, SILK_RESAMPLER_UP2_HQ_0, SILK_RESAMPLER_UP2_HQ_1};

const FIR_ORDER: usize = 8;
const BATCH_MS: usize = 10;

fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

fn sat16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn smulwb(a: i32, b: i16) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

fn smlawb(a: i32, b: i32, c: i16) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

#[derive(Clone, Copy)]
pub struct Resampler {
    iir: [i32; 6],
    fir: [i16; FIR_ORDER],
    delay_buf: [i16; 48],
    batch_size: usize,
    inv_ratio_q16: i32,
    fs_in_khz: usize,
    fs_out_khz: usize,
    input_delay: usize,
}

impl Resampler {
    pub fn new() -> Self {
        Self {
            iir: [0; 6],
            fir: [0; FIR_ORDER],
            delay_buf: [0; 48],
            batch_size: 0,
            inv_ratio_q16: 0,
            fs_in_khz: 0,
            fs_out_khz: 0,
            input_delay: 0,
        }
    }

    pub fn init(&mut self, fs_in_hz: usize, fs_out_hz: usize) {
        self.iir = [0; 6];
        self.fir = [0; FIR_ORDER];
        self.delay_buf = [0; 48];
        self.fs_in_khz = fs_in_hz / 1000;
        self.fs_out_khz = fs_out_hz / 1000;
        self.batch_size = self.fs_in_khz * BATCH_MS;
        // Decoder delay matrix, input rows 8/12/16 kHz and output column 48 kHz.
        self.input_delay = match self.fs_in_khz {
            8 => 0,
            12 => 4,
            _ => 7,
        };
        // Up-sample by two, then interpolate with the 12-phase FIR (up2x = 1).
        self.inv_ratio_q16 = ((fs_in_hz << 15) / fs_out_hz) as i32;
        self.inv_ratio_q16 <<= 2;
        while ((self.inv_ratio_q16 as i64 * fs_out_hz as i64) >> 16) < (fs_in_hz << 1) as i64 {
            self.inv_ratio_q16 += 1;
        }
    }

    fn up2_hq(&mut self, out: &mut [i16], input: &[i16]) {
        for (k, &sample) in input.iter().enumerate() {
            let in32 = i32::from(sample) << 10;
            // Even phase.
            let mut y = in32.wrapping_sub(self.iir[0]);
            let mut x = smulwb(y, SILK_RESAMPLER_UP2_HQ_0[0]);
            let mut out1 = self.iir[0].wrapping_add(x);
            self.iir[0] = in32.wrapping_add(x);
            y = out1.wrapping_sub(self.iir[1]);
            x = smulwb(y, SILK_RESAMPLER_UP2_HQ_0[1]);
            let mut out2 = self.iir[1].wrapping_add(x);
            self.iir[1] = out1.wrapping_add(x);
            y = out2.wrapping_sub(self.iir[2]);
            x = smlawb(y, y, SILK_RESAMPLER_UP2_HQ_0[2]);
            out1 = self.iir[2].wrapping_add(x);
            self.iir[2] = out2.wrapping_add(x);
            out[2 * k] = sat16(rshift_round(out1, 10));

            // Odd phase.
            y = in32.wrapping_sub(self.iir[3]);
            x = smulwb(y, SILK_RESAMPLER_UP2_HQ_1[0]);
            out1 = self.iir[3].wrapping_add(x);
            self.iir[3] = in32.wrapping_add(x);
            y = out1.wrapping_sub(self.iir[4]);
            x = smulwb(y, SILK_RESAMPLER_UP2_HQ_1[1]);
            out2 = self.iir[4].wrapping_add(x);
            self.iir[4] = out1.wrapping_add(x);
            y = out2.wrapping_sub(self.iir[5]);
            x = smlawb(y, y, SILK_RESAMPLER_UP2_HQ_1[2]);
            out1 = self.iir[5].wrapping_add(x);
            self.iir[5] = out2.wrapping_add(x);
            out[2 * k + 1] = sat16(rshift_round(out1, 10));
        }
    }

    fn interpolate(
        &mut self,
        out: &mut [i16],
        buf: &[i16],
        max_index_q16: i32,
        increment: i32,
    ) -> usize {
        let mut written = 0usize;
        let mut index_q16 = 0i32;
        while index_q16 < max_index_q16 && written < out.len() {
            let table_index = ((((index_q16 & 0xFFFF) as i64 * 12) >> 16) as usize).min(11);
            let base = (index_q16 >> 16) as usize;
            let first = &SILK_RESAMPLER_FRAC_FIR_12[table_index];
            let second = &SILK_RESAMPLER_FRAC_FIR_12[11 - table_index];
            let tap = |offset: usize| -> i32 {
                buf.get(base + offset).copied().map(i32::from).unwrap_or(0)
            };
            let mut res_q15 = tap(0) * i32::from(first[0]);
            res_q15 += tap(1) * i32::from(first[1]);
            res_q15 += tap(2) * i32::from(first[2]);
            res_q15 += tap(3) * i32::from(first[3]);
            res_q15 += tap(4) * i32::from(second[3]);
            res_q15 += tap(5) * i32::from(second[2]);
            res_q15 += tap(6) * i32::from(second[1]);
            res_q15 += tap(7) * i32::from(second[0]);
            out[written] = sat16(rshift_round(res_q15, 15));
            written += 1;
            index_q16 = index_q16.wrapping_add(increment);
        }
        written
    }

    fn iir_fir(&mut self, out: &mut [i16], input: &[i16]) -> usize {
        let capacity = 2 * self.batch_size + FIR_ORDER;
        let mut buf = vec![0i16; capacity];
        buf[..FIR_ORDER].copy_from_slice(&self.fir);
        let mut in_pos = 0usize;
        let mut remaining = input.len();
        let mut out_pos = 0usize;
        loop {
            let n = remaining.min(self.batch_size);
            self.up2_hq(
                &mut buf[FIR_ORDER..FIR_ORDER + 2 * n],
                &input[in_pos..in_pos + n],
            );
            let max_index_q16 = (n as i32) << 17;
            out_pos +=
                self.interpolate(&mut out[out_pos..], &buf, max_index_q16, self.inv_ratio_q16);
            in_pos += n;
            remaining -= n;
            if remaining > 0 {
                let start = n * 2;
                buf.copy_within(start..start + FIR_ORDER, 0);
            } else {
                let start = n * 2;
                self.fir.copy_from_slice(&buf[start..start + FIR_ORDER]);
                break;
            }
        }
        out_pos
    }

    /// Converts one SILK frame into `fs_out_hz` samples, one channel.
    pub fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let n = self.fs_in_khz - self.input_delay;
        self.delay_buf[self.input_delay..self.input_delay + n].copy_from_slice(&input[..n]);
        let mut delayed = [0i16; 48];
        delayed[..self.fs_in_khz].copy_from_slice(&self.delay_buf[..self.fs_in_khz]);
        self.iir_fir(&mut out[..self.fs_out_khz], &delayed[..self.fs_in_khz]);
        let rest = input.len() - self.fs_in_khz;
        if rest > 0 {
            let count = out.len() - self.fs_out_khz;
            self.iir_fir(
                &mut out[self.fs_out_khz..self.fs_out_khz + count],
                &input[n..n + rest],
            );
        }
        let tail = input.len() - self.input_delay;
        self.delay_buf[..self.input_delay].copy_from_slice(&input[tail..]);
    }
}
