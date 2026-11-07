//! Fixed-point core synthesis used by the lossless extension.
//!
//! The DTS-HD residual is expressed against the core decoder's integer PCM
//! output, so DTS-HD MA needs the fixed-point QMF bank, not the floating point
//! one used for plain core playback. The arithmetic mirrors the reference
//! decoder bit for bit: 32- and 64-band inverse MDCT, the polyphase synthesis
//! windows and the LFE interpolator.

use crate::fixed_tables as t;

pub const HISTORY: usize = 8;

pub fn norm(a: i64, bits: i32) -> i32 {
    if bits > 0 {
        ((a + (1i64 << (bits - 1))) >> bits) as i32
    } else {
        a as i32
    }
}

pub fn mul15(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 15)
}

pub fn mul16(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 16)
}

pub fn mul22(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 22)
}

pub fn mul23(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 23)
}

pub fn mul17(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 17)
}

pub fn mul31(a: i32, b: i32) -> i32 {
    norm(a as i64 * b as i64, 31)
}

pub fn clip23(a: i32) -> i32 {
    a.clamp(-(1 << 23), (1 << 23) - 1)
}

fn sum_a(input: &[i32], out: &mut [i32], len: usize) {
    for i in 0..len {
        out[i] = input[2 * i].wrapping_add(input[2 * i + 1]);
    }
}

fn sum_b(input: &[i32], out: &mut [i32], len: usize) {
    out[0] = input[0];
    for i in 1..len {
        out[i] = input[2 * i].wrapping_add(input[2 * i - 1]);
    }
}

fn sum_c(input: &[i32], out: &mut [i32], len: usize) {
    for i in 0..len {
        out[i] = input[2 * i];
    }
}

fn sum_d(input: &[i32], out: &mut [i32], len: usize) {
    out[0] = input[1];
    for i in 1..len {
        out[i] = input[2 * i - 1].wrapping_add(input[2 * i + 1]);
    }
}

fn dct_a(input: &[i32], out: &mut [i32]) {
    for i in 0..8 {
        let mut res = 0i64;
        for j in 0..8 {
            res += t::DCT_A[i][j] as i64 * input[j] as i64;
        }
        out[i] = norm(res, 23);
    }
}

fn dct_b(input: &[i32], out: &mut [i32]) {
    for i in 0..8 {
        let mut res = input[0] as i64 * (1i64 << 23);
        for j in 0..7 {
            res += t::DCT_B[i][j] as i64 * input[1 + j] as i64;
        }
        out[i] = norm(res, 23);
    }
}

fn mod_a(input: &[i32], out: &mut [i32]) {
    for i in 0..8 {
        out[i] = mul23(t::MOD_A[i], input[i].wrapping_add(input[8 + i]));
    }
    for i in 8..16 {
        let k = 15 - i;
        out[i] = mul23(t::MOD_A[i], input[k].wrapping_sub(input[8 + k]));
    }
}

fn mod_b(input: &mut [i32], out: &mut [i32]) {
    for i in 0..8 {
        input[8 + i] = mul23(t::MOD_B[i], input[8 + i]);
    }
    for i in 0..8 {
        out[i] = input[i].wrapping_add(input[8 + i]);
    }
    for i in 8..16 {
        let k = 15 - i;
        out[i] = input[k].wrapping_sub(input[8 + k]);
    }
}

fn mod_c(input: &[i32], out: &mut [i32]) {
    for i in 0..16 {
        out[i] = mul23(t::MOD_C[i], input[i].wrapping_add(input[16 + i]));
    }
    for i in 16..32 {
        let k = 31 - i;
        out[i] = mul23(t::MOD_C[i], input[k].wrapping_sub(input[16 + k]));
    }
}

fn mod64_a(input: &[i32], out: &mut [i32]) {
    for i in 0..16 {
        out[i] = mul23(t::MOD64_A[i], input[i].wrapping_add(input[16 + i]));
    }
    for i in 16..32 {
        let k = 31 - i;
        out[i] = mul23(t::MOD64_A[i], input[k].wrapping_sub(input[16 + k]));
    }
}

fn mod64_b(input: &mut [i32], out: &mut [i32]) {
    for i in 0..16 {
        input[16 + i] = mul23(t::MOD64_B[i], input[16 + i]);
    }
    for i in 0..16 {
        out[i] = input[i].wrapping_add(input[16 + i]);
    }
    for i in 16..32 {
        let k = 31 - i;
        out[i] = input[k].wrapping_sub(input[16 + k]);
    }
}

fn mod64_c(input: &[i32], out: &mut [i32]) {
    for i in 0..32 {
        out[i] = mul23(t::MOD64_C[i], input[i].wrapping_add(input[32 + i]));
    }
    for i in 32..64 {
        let k = 63 - i;
        out[i] = mul23(t::MOD64_C[i], input[k].wrapping_sub(input[32 + k]));
    }
}

fn clp_v(input: &mut [i32]) {
    for v in input.iter_mut() {
        *v = clip23(*v);
    }
}

fn imdct_half_32(input: &[i32; 32]) -> [i32; 32] {
    let mut buf_a = [0i32; 32];
    let mut buf_b = [0i32; 32];
    let mag: i64 = input.iter().map(|v| (*v as i64).abs()).sum();
    let shift = if mag > 0x40_0000 { 2 } else { 0 };
    let round = if shift > 0 { 1 << (shift - 1) } else { 0 };
    for i in 0..32 {
        buf_a[i] = (input[i] + round) >> shift;
    }

    sum_a(&buf_a, &mut buf_b[0..], 16);
    sum_b(&buf_a, &mut buf_b[16..], 16);
    clp_v(&mut buf_b);

    sum_a(&buf_b[0..], &mut buf_a[0..], 8);
    sum_b(&buf_b[0..], &mut buf_a[8..], 8);
    sum_c(&buf_b[16..], &mut buf_a[16..], 8);
    sum_d(&buf_b[16..], &mut buf_a[24..], 8);
    clp_v(&mut buf_a);

    dct_a(&buf_a[0..], &mut buf_b[0..]);
    dct_b(&buf_a[8..], &mut buf_b[8..]);
    dct_b(&buf_a[16..], &mut buf_b[16..]);
    dct_b(&buf_a[24..], &mut buf_b[24..]);
    clp_v(&mut buf_b);

    mod_a(&buf_b[0..], &mut buf_a[0..]);
    mod_b(&mut buf_b[16..], &mut buf_a[16..]);
    clp_v(&mut buf_a);

    mod_c(&buf_a, &mut buf_b);

    for v in buf_b.iter_mut() {
        *v = clip23((*v as i64 * (1i64 << shift)) as i32);
    }
    let mut out = [0i32; 32];
    for i in 0..16 {
        let k = 31 - i;
        out[i] = clip23(buf_b[i].wrapping_sub(buf_b[k]));
        out[16 + i] = clip23(buf_b[i].wrapping_add(buf_b[k]));
    }
    out
}

fn imdct_half_64(input: &[i32; 64]) -> [i32; 64] {
    let mut buf_a = [0i32; 64];
    let mut buf_b = [0i32; 64];
    let mag: i64 = input.iter().map(|v| (*v as i64).abs()).sum();
    let shift = if mag > 0x40_0000 { 2 } else { 0 };
    let round = if shift > 0 { 1 << (shift - 1) } else { 0 };
    for i in 0..64 {
        buf_a[i] = (input[i] + round) >> shift;
    }

    sum_a(&buf_a, &mut buf_b[0..], 32);
    sum_b(&buf_a, &mut buf_b[32..], 32);
    clp_v(&mut buf_b);

    sum_a(&buf_b[0..], &mut buf_a[0..], 16);
    sum_b(&buf_b[0..], &mut buf_a[16..], 16);
    sum_c(&buf_b[32..], &mut buf_a[32..], 16);
    sum_d(&buf_b[32..], &mut buf_a[48..], 16);
    clp_v(&mut buf_a);

    sum_a(&buf_a[0..], &mut buf_b[0..], 8);
    sum_b(&buf_a[0..], &mut buf_b[8..], 8);
    sum_c(&buf_a[16..], &mut buf_b[16..], 8);
    sum_d(&buf_a[16..], &mut buf_b[24..], 8);
    sum_c(&buf_a[32..], &mut buf_b[32..], 8);
    sum_d(&buf_a[32..], &mut buf_b[40..], 8);
    sum_c(&buf_a[48..], &mut buf_b[48..], 8);
    sum_d(&buf_a[48..], &mut buf_b[56..], 8);
    clp_v(&mut buf_b);

    dct_a(&buf_b[0..], &mut buf_a[0..]);
    for k in 1..8 {
        dct_b(&buf_b[k * 8..], &mut buf_a[k * 8..]);
    }
    clp_v(&mut buf_a);

    mod_a(&buf_a[0..], &mut buf_b[0..]);
    mod_b(&mut buf_a[16..], &mut buf_b[16..]);
    mod_b(&mut buf_a[32..], &mut buf_b[32..]);
    mod_b(&mut buf_a[48..], &mut buf_b[48..]);
    clp_v(&mut buf_b);

    mod64_a(&buf_b[0..], &mut buf_a[0..]);
    mod64_b(&mut buf_b[32..], &mut buf_a[32..]);
    clp_v(&mut buf_a);

    mod64_c(&buf_a, &mut buf_b);

    for v in buf_b.iter_mut() {
        *v = clip23((*v as i64 * (1i64 << shift)) as i32);
    }
    let mut out = [0i32; 64];
    for i in 0..32 {
        let k = 63 - i;
        out[i] = clip23(buf_b[i].wrapping_sub(buf_b[k]));
        out[32 + i] = clip23(buf_b[i].wrapping_add(buf_b[k]));
    }
    out
}

/// Fixed-point polyphase synthesis history for one channel.
pub struct FixedQmf {
    pub hist1: [i32; 1024],
    pub hist2: [i32; 64],
    pub offset: usize,
}

impl FixedQmf {
    pub fn new() -> Self {
        Self {
            hist1: [0; 1024],
            hist2: [0; 64],
            offset: 0,
        }
    }

    pub fn reset(&mut self) {
        self.hist1.fill(0);
        self.hist2.fill(0);
        self.offset = 0;
    }
}

impl Default for FixedQmf {
    fn default() -> Self {
        Self::new()
    }
}

/// One fixed-point 32-band synthesis block from 32 subband samples.
pub fn synth32(qmf: &mut FixedQmf, window: &[i32], input: &[i32; 32], out: &mut [i32]) {
    let base = qmf.offset;
    let time = imdct_half_32(input);
    qmf.hist1[base..base + 32].copy_from_slice(&time);
    for i in 0..16 {
        let mut a = qmf.hist2[i] as i64 * (1i64 << 21);
        let mut b = qmf.hist2[i + 16] as i64 * (1i64 << 21);
        let mut c = 0i64;
        let mut d = 0i64;
        let mut j = 0usize;
        while j < 512 - base {
            a += window[i + j] as i64 * qmf.hist1[base + i + j] as i64;
            b += window[i + j + 16] as i64 * qmf.hist1[base + 15 - i + j] as i64;
            c += window[i + j + 32] as i64 * qmf.hist1[base + 16 + i + j] as i64;
            d += window[i + j + 48] as i64 * qmf.hist1[base + 31 - i + j] as i64;
            j += 64;
        }
        while j < 512 {
            a += window[i + j] as i64 * qmf.hist1[base + i + j - 512] as i64;
            b += window[i + j + 16] as i64 * qmf.hist1[base + 15 - i + j - 512] as i64;
            c += window[i + j + 32] as i64 * qmf.hist1[base + 16 + i + j - 512] as i64;
            d += window[i + j + 48] as i64 * qmf.hist1[base + 31 - i + j - 512] as i64;
            j += 64;
        }
        out[i] = clip23(norm(a, 21));
        out[i + 16] = clip23(norm(b, 21));
        qmf.hist2[i] = norm(c, 21);
        qmf.hist2[i + 16] = norm(d, 21);
    }
    qmf.offset = (base + 512 - 32) & 511;
}

/// One fixed-point 64-band synthesis block from 64 subband samples.
pub fn synth64(qmf: &mut FixedQmf, window: &[i32], input: &[i32; 64], out: &mut [i32]) {
    let base = qmf.offset;
    let time = imdct_half_64(input);
    qmf.hist1[base..base + 64].copy_from_slice(&time);
    for i in 0..32 {
        let mut a = qmf.hist2[i] as i64 * (1i64 << 20);
        let mut b = qmf.hist2[i + 32] as i64 * (1i64 << 20);
        let mut c = 0i64;
        let mut d = 0i64;
        let mut j = 0usize;
        while j < 1024 - base {
            a += window[i + j] as i64 * qmf.hist1[base + i + j] as i64;
            b += window[i + j + 32] as i64 * qmf.hist1[base + 31 - i + j] as i64;
            c += window[i + j + 64] as i64 * qmf.hist1[base + 32 + i + j] as i64;
            d += window[i + j + 96] as i64 * qmf.hist1[base + 63 - i + j] as i64;
            j += 128;
        }
        while j < 1024 {
            a += window[i + j] as i64 * qmf.hist1[base + i + j - 1024] as i64;
            b += window[i + j + 32] as i64 * qmf.hist1[base + 31 - i + j - 1024] as i64;
            c += window[i + j + 64] as i64 * qmf.hist1[base + 32 + i + j - 1024] as i64;
            d += window[i + j + 96] as i64 * qmf.hist1[base + 63 - i + j - 1024] as i64;
            j += 128;
        }
        out[i] = clip23(norm(a, 20));
        out[i + 32] = clip23(norm(b, 20));
        qmf.hist2[i] = norm(c, 20);
        qmf.hist2[i + 32] = norm(d, 20);
    }
    qmf.offset = (base + 1024 - 64) & 1023;
}

/// Synthesize one channel from 32 subbands with the fixed-point 32-band bank.
pub fn synthesize_32(
    qmf: &mut FixedQmf,
    window: &[i32],
    subband: &[&[i32]; 32],
    npcmblocks: usize,
    out: &mut [i32],
) {
    for j in 0..npcmblocks {
        let mut input = [0i32; 32];
        for i in 0..32 {
            input[i] = subband[i][j];
        }
        synth32(qmf, window, &input, &mut out[j * 32..]);
    }
}

/// Synthesize one channel from 64 subbands with the fixed-point 64-band bank.
pub fn synthesize_64(
    qmf: &mut FixedQmf,
    window: &[i32],
    subband: &[&[i32]; 64],
    npcmblocks: usize,
    out: &mut [i32],
) {
    for j in 0..npcmblocks {
        let mut input = [0i32; 64];
        for i in 0..64 {
            input[i] = subband[i][j];
        }
        synth64(qmf, window, &input, &mut out[j * 64..]);
    }
}

/// Fixed-point LFE interpolation from decimated history to the PCM buffer.
pub fn lfe_fir(out: &mut [i32], history: &[i32], npcmblocks: usize) {
    let nlfesamples = npcmblocks >> 1;
    let coeff = &t::lfe_fir_64;
    for i in 0..nlfesamples {
        for j in 0..32 {
            let mut a = 0i64;
            let mut b = 0i64;
            for k in 0..8 {
                let sample = history[HISTORY + i - k] as i64;
                a += coeff[j * 8 + k] as i64 * sample;
                b += coeff[255 - j * 8 - k] as i64 * sample;
            }
            out[i * 64 + j] = clip23(norm(a, 23));
            out[i * 64 + 32 + j] = clip23(norm(b, 23));
        }
    }
}

/// Doubles a 48 kHz LFE signal to 96 kHz for X96 synthesis.
pub fn lfe_x96(dst: &mut [i32], src: &[i32], hist: &mut i32, len: usize) {
    let mut prev = *hist;
    for i in 0..len {
        let a = 2_097_471i64 * src[i] as i64 + 6_291_137i64 * prev as i64;
        let b = 6_291_137i64 * src[i] as i64 + 2_097_471i64 * prev as i64;
        prev = src[i];
        dst[i * 2] = clip23(norm(a, 23));
        dst[i * 2 + 1] = clip23(norm(b, 23));
    }
    *hist = prev;
}

pub fn window(perfect: bool) -> &'static [i32] {
    if perfect {
        &t::fir_32bands_perfect
    } else {
        &t::fir_32bands_nonperfect
    }
}
