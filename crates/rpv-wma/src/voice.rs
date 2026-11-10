//! Windows Media Audio Voice decoder (`wmavoice`).
//!
//! WMA Voice is a CELP speech codec. A packet of `block_align` bytes holds superframes of
//! three 160-sample frames; a superframe may continue into the next packet ("spillover").
//! Each frame states its type through a variable bit mode tree from the extradata: comfort
//! noise, a hardcoded codebook, or an adaptive codebook (per-frame or per-block pitch) plus a
//! fixed codebook of pitch-adaptive window pulses or algebraic pulse pairs. LSPs, coded per
//! frame or once per superframe with residuals, drive the synthesis filter. An optional
//! postfilter smooths the excitation along the pitch, applies a Wiener denoising filter
//! built in the frequency domain, controls the gain and removes DC.
//!
//! Everything follows FFmpeg's `wmavoice` decoder operation by operation, including its
//! packet and spillover handling, its error recovery and the end-of-stream drain. The
//! postfilter's transforms differ: the reference's FFTs factor the sums differently, and
//! its quantised filter indices can land one step apart where a value sits on a rounding
//! boundary, so the output stays within a tolerance of FFmpeg's (see the crate's voice
//! oracle) rather than equal to it.

use crate::{Bits, Vlc, voice_tables as t};
use rpv_amr::celp;
use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::OnceLock;

const MAX_BLOCKS: usize = 8;
const MAX_LSPS: usize = 16;
const MAX_FRAMESIZE: usize = 160;
const MAX_SIGNAL_HISTORY: usize = 416;
const MAX_SFRAMESIZE: usize = MAX_FRAMESIZE * 3;
const SFRAME_CACHE_MAXSIZE: usize = 256;
/// Decoder calls per packet; each one consumes input or a counted superframe.
const MAX_CALLS_PER_PACKET: usize = 1 << 16;

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("WMA Voice {what}"))
}

/// Whether `codec` is WMA Voice.
pub fn is_wma_voice(codec: &Codec) -> bool {
    matches!(codec, Codec::Other(name) if name == "wmavoice")
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Acb {
    None,
    Asymmetric,
    Hamming,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Fcb {
    Silence,
    Hardcoded,
    AwPulses,
    ExcPulses,
}

/// A frame type: blocks per frame (and their log2), codebooks and pulse pairs.
struct FrameDesc {
    n_blocks: usize,
    log_n_blocks: u32,
    acb: Acb,
    fcb: Fcb,
    dbl_pulses: usize,
}

const fn desc(n_blocks: usize, log_n_blocks: u32, acb: Acb, fcb: Fcb, dbl: usize) -> FrameDesc {
    FrameDesc {
        n_blocks,
        log_n_blocks,
        acb,
        fcb,
        dbl_pulses: dbl,
    }
}

const FRAME_DESCS: [FrameDesc; 17] = [
    desc(1, 0, Acb::None, Fcb::Silence, 0),
    desc(2, 1, Acb::None, Fcb::Hardcoded, 0),
    desc(2, 1, Acb::Asymmetric, Fcb::AwPulses, 0),
    desc(2, 1, Acb::Asymmetric, Fcb::ExcPulses, 2),
    desc(2, 1, Acb::Asymmetric, Fcb::ExcPulses, 5),
    desc(4, 2, Acb::Asymmetric, Fcb::ExcPulses, 0),
    desc(4, 2, Acb::Asymmetric, Fcb::ExcPulses, 2),
    desc(4, 2, Acb::Asymmetric, Fcb::ExcPulses, 5),
    desc(2, 1, Acb::Hamming, Fcb::ExcPulses, 0),
    desc(2, 1, Acb::Hamming, Fcb::ExcPulses, 2),
    desc(2, 1, Acb::Hamming, Fcb::ExcPulses, 5),
    desc(4, 2, Acb::Hamming, Fcb::ExcPulses, 0),
    desc(4, 2, Acb::Hamming, Fcb::ExcPulses, 2),
    desc(4, 2, Acb::Hamming, Fcb::ExcPulses, 5),
    desc(8, 3, Acb::Hamming, Fcb::ExcPulses, 0),
    desc(8, 3, Acb::Hamming, Fcb::ExcPulses, 2),
    desc(8, 3, Acb::Hamming, Fcb::ExcPulses, 5),
];

/// The frame type code: canonical lengths, symbols in list order.
const FRAME_TYPE_LENGTHS: [u8; 22] = [
    2, 2, 2, 4, 4, 4, 6, 6, 6, 8, 8, 8, 10, 10, 10, 12, 12, 12, 14, 14, 14, 14,
];

/// Twiddles of a length `n` complex DFT, in double precision.
struct Dft {
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl Dft {
    fn new(n: usize) -> Self {
        let angle = |k: usize| 2.0 * PI * k as f64 / n as f64;
        Self {
            cos: (0..n).map(|k| angle(k).cos()).collect(),
            sin: (0..n).map(|k| angle(k).sin()).collect(),
        }
    }

    /// Forward DFT of the complex pairs in `buf[..2n]`, in place, rounded to single precision.
    fn forward(&self, buf: &mut [f32]) {
        let n = self.cos.len();
        let mut out = vec![0f32; 2 * n];
        for k in 0..n {
            let (mut re, mut im) = (0f64, 0f64);
            for j in 0..n {
                let (c, s) = (self.cos[j * k % n], self.sin[j * k % n]);
                let (a, b) = (f64::from(buf[2 * j]), f64::from(buf[2 * j + 1]));
                re += a * c + b * s;
                im += b * c - a * s;
            }
            out[2 * k] = re as f32;
            out[2 * k + 1] = im as f32;
        }
        buf[..2 * n].copy_from_slice(&out);
    }
}

/// The postfilter's transforms with the reference's conventions: a 128-point real DFT and
/// its unnormalised inverse, and the 64-point DCT-I and DST-I built on a half-complex real
/// DFT, whose odd-length post-processing writes particular values into some outputs (and
/// scratch values past them) that the filter then reads.
struct Transforms {
    rdft: Dft,
    dct_sub: Dft,
    dst_sub: Dft,
    /// 8-bit sine and cosine over `[-pi, pi]`.
    sin: [f32; 511],
    cos: [f32; 511],
}

impl Transforms {
    fn new() -> Self {
        let mut cos = [0f32; 511];
        let mut sin = [0f32; 511];
        for (i, value) in cos.iter_mut().take(256).enumerate() {
            *value = (((i as f64 + 0.5) * (PI / (2.0 * 256.0))) as f32).sin();
        }
        sin[255..511].copy_from_slice(&cos[..256]);
        for n in 0..255 {
            sin[n] = -sin[510 - n];
            cos[510 - n] = cos[n];
        }
        Self {
            rdft: Dft::new(128),
            dct_sub: Dft::new(63),
            dst_sub: Dft::new(65),
            sin,
            cos,
        }
    }

    /// Real DFT of `input[..128]`: 65 complex bins, interleaved.
    fn rdft(&self, input: &[f32]) -> [f32; 0x82] {
        let mut out = [0f32; 0x82];
        for k in 0..=64 {
            let (mut re, mut im) = (0f64, 0f64);
            for (n, &x) in input[..128].iter().enumerate() {
                let at = n * k % 128;
                re += f64::from(x) * self.rdft.cos[at];
                im -= f64::from(x) * self.rdft.sin[at];
            }
            out[2 * k] = re as f32;
            out[2 * k + 1] = if k == 0 || k == 64 { 0.0 } else { im as f32 };
        }
        out
    }

    /// Unnormalised inverse of [`Transforms::rdft`] (the DC bin's imaginary part and the
    /// Nyquist bin's are ignored).
    fn irdft(&self, input: &[f32], out: &mut [f32]) {
        for (n, value) in out[..128].iter_mut().enumerate() {
            let mut sum =
                f64::from(input[0]) + f64::from(input[128]) * if n % 2 == 0 { 1.0 } else { -1.0 };
            for k in 1..64 {
                let at = n * k % 128;
                sum += 2.0
                    * (f64::from(input[2 * k]) * self.rdft.cos[at]
                        - f64::from(input[2 * k + 1]) * self.rdft.sin[at]);
            }
            *value = sum as f32;
        }
    }

    /// The reference's forward half-complex real DFT of odd half length (`len % 4 == 2`),
    /// scale 1/64: real or imaginary parts, written in its order into a 130-value buffer.
    fn half_rdft(&self, src: &[f32], len: usize, real: bool, sub: &Dft) -> [f32; 0x84] {
        let len2 = len >> 1;
        let len4 = len >> 2;
        let scale = 1.0f32 / 64.0;
        let m = scale;
        let fact = [
            m,
            m,
            m,
            -m,
            0.5 * m,
            if real { 1.0 / scale } else { -0.5 * m },
            0.5 * m,
            -0.5 * m,
        ];
        let f = 2.0 * PI / len as f64;
        let tcos = |i: usize| (i as f64 * f).cos() as f32;
        let tsin = |i: usize| -(((len - i * 4) as f64 / 4.0 * f).cos() as f32);
        let mut buf = [0f32; 0x84];
        buf[..len].copy_from_slice(&src[..len]);
        sub.forward(&mut buf);
        let mut tmp_dc = buf[0];
        buf[0] = tmp_dc + buf[1];
        tmp_dc -= buf[1];
        buf[0] *= fact[0];
        tmp_dc *= fact[1];
        buf[2 * len4] *= fact[2];
        let butterfly = |buf: &[f32; 0x84], i: usize, j: usize| {
            let (sf_re, sf_im) = (buf[2 * i], buf[2 * i + 1]);
            let (sl_re, sl_im) = (buf[2 * j], buf[2 * j + 1]);
            let t0 = if real {
                fact[4] * (sf_re + sl_re)
            } else {
                fact[5] * (sf_im - sl_im)
            };
            let t1 = fact[6] * (sf_im + sl_im);
            let t2 = fact[7] * (sf_re - sl_re);
            (t0, t1, t2)
        };
        let (t0, t1, t2) = butterfly(&buf, len4, len4 + 1);
        let tmp_mid = if real {
            t0 - (t1 * tcos(len4) - t2 * tsin(len4))
        } else {
            t0 + (t1 * tsin(len4) + t2 * tcos(len4))
        };
        for i in 1..=len4 {
            let (t0, t1, t2) = butterfly(&buf, i, len2 - i);
            if real {
                let t3 = t1 * tcos(i) - t2 * tsin(i);
                buf[i] = t0 + t3;
                buf[len - i] = t0 - t3;
            } else {
                let t3 = t1 * tsin(i) + t2 * tcos(i);
                buf[i - 1] = t3 - t0;
                buf[len - i - 1] = t0 + t3;
            }
        }
        for i in 1..len4 + usize::from(!real) {
            buf[len2 - i] = buf[len - i];
        }
        if real {
            buf[len2] = tmp_dc;
            buf[len4 + 1] = tmp_mid * fact[5];
        } else {
            buf[len4] = tmp_mid;
        }
        buf
    }

    /// 64-point DCT-I of `src[..64]`, scale 1/64.
    fn dct_i(&self, src: &[f32]) -> [f32; 0x84] {
        let mut tmp = [0f32; 130];
        for i in 0..63 {
            tmp[i] = src[i];
            tmp[126 - i] = src[i];
        }
        tmp[63] = src[63];
        self.half_rdft(&tmp, 126, true, &self.dct_sub)
    }

    /// 64-point DST-I of `src[..64]`, scale 1/64.
    fn dst_i(&self, src: &[f32]) -> [f32; 0x84] {
        let mut tmp = [0f32; 130];
        for i in 1..65 {
            tmp[i] = -src[i - 1];
            tmp[130 - i] = src[i - 1];
        }
        self.half_rdft(&tmp, 130, false, &self.dst_sub)
    }
}

struct Codes {
    frame_type: Vlc,
    transforms: Transforms,
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| Codes {
        frame_type: Vlc::from_lengths(FRAME_TYPE_LENGTHS),
        transforms: Transforms::new(),
    })
}

fn ceil_log2(value: u32) -> u32 {
    crate::log2(value.wrapping_sub(1).wrapping_shl(1))
}

/// Stream parameters fixed at initialisation.
struct Params {
    sample_rate: u32,
    block_align: usize,
    spillover_bitsize: u32,
    do_apf: bool,
    denoise_strength: usize,
    denoise_tilt_corr: bool,
    dc_level: u32,
    lsps: usize,
    lsp_q_mode: bool,
    lsp_def_mode: bool,
    vbm_tree: [i8; 25],
    min_pitch_val: i32,
    max_pitch_val: i32,
    pitch_nbits: u32,
    block_pitch_nbits: u32,
    block_pitch_range: i32,
    block_delta_pitch_nbits: u32,
    block_delta_pitch_hrange: i32,
    block_conv_table: [i32; 4],
    history_nsamples: usize,
}

impl Params {
    fn new(stream: &StreamInfo, block_align: u32) -> Result<Self> {
        let edata = &stream.extradata;
        if edata.len() != 46 {
            return Err(invalid("extradata size"));
        }
        if block_align == 0 || block_align > 1 << 22 {
            return Err(invalid("block alignment"));
        }
        let flags = u32::from_le_bytes([edata[18], edata[19], edata[20], edata[21]]);
        let denoise_strength = ((flags >> 2) & 0xf) as usize;
        if denoise_strength >= 12 {
            return Err(invalid("denoise strength"));
        }
        let lsps = if flags & 0x1000 != 0 { 16 } else { 10 };
        let mut gb = Bits::new(&edata[22..], 24 * 8);
        let mut vbm_tree = [-1i8; 25];
        let mut cntr = [0usize; 8];
        for n in 0..17 {
            let res = gb.read(3)? as usize;
            if cntr[res] > 3 {
                return Err(invalid("frame type tree"));
            }
            vbm_tree[res * 3 + cntr[res]] = n;
            cntr[res] += 1;
        }
        let rate = stream.sample_rate as i64;
        if rate == 0 || rate >= i64::from(i32::MAX / (256 * 37)) {
            return Err(invalid("sample rate"));
        }
        let min_pitch_val = (((rate << 8) / 400 + 50) >> 8) as i32;
        let max_pitch_val = (((rate << 8) * 37 / 2000 + 50) >> 8) as i32;
        let pitch_range = max_pitch_val - min_pitch_val;
        if pitch_range <= 0 {
            return Err(invalid("pitch range"));
        }
        let history_nsamples = (max_pitch_val + 8) as usize;
        if min_pitch_val < 1 || history_nsamples > MAX_SIGNAL_HISTORY {
            return Err(Error::Unsupported(format!(
                "WMA Voice at {rate} Hz (the reference decodes 322 to 22097 Hz)"
            )));
        }
        let block_conv_table = [
            min_pitch_val,
            (pitch_range * 25) >> 6,
            (pitch_range * 44) >> 6,
            max_pitch_val - 1,
        ];
        let block_delta_pitch_hrange = (pitch_range >> 3) & !0xf;
        if block_delta_pitch_hrange <= 0 {
            return Err(invalid("pitch delta range"));
        }
        let block_pitch_range = block_conv_table[2]
            + block_conv_table[3]
            + 1
            + 2 * (block_conv_table[1] - 2 * min_pitch_val);
        Ok(Self {
            sample_rate: stream.sample_rate,
            block_align: block_align as usize,
            spillover_bitsize: 3 + ceil_log2(block_align),
            do_apf: flags & 1 != 0,
            denoise_strength,
            denoise_tilt_corr: flags & 0x40 != 0,
            dc_level: (flags >> 7) & 0xf,
            lsps,
            lsp_q_mode: flags & 0x2000 != 0,
            lsp_def_mode: flags & 0x4000 != 0,
            vbm_tree,
            min_pitch_val,
            max_pitch_val,
            pitch_nbits: ceil_log2(pitch_range as u32),
            block_pitch_nbits: ceil_log2(block_pitch_range.max(0) as u32),
            block_pitch_range,
            block_delta_pitch_nbits: 1 + ceil_log2(block_delta_pitch_hrange as u32),
            block_delta_pitch_hrange,
            block_conv_table,
            history_nsamples,
        })
    }
}

/// The reference's integer clip, which tolerates `max < min`.
fn clip(value: i32, min: i32, max: i32) -> i32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn mul16(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

/// The reference's comfort noise offset: a pseudo-random index into the standard codebook
/// from the frame counter and block number, in `[0, 1000 - block_size]`.
fn prng(frame_cntr: i32, block_num: usize, block_size: usize) -> usize {
    const DIV_TBL: [[u32; 2]; 9] = [
        [8332, 3 * 715_827_883],
        [4545, 0],
        [3124, 11 * 268_435_456],
        [2380, 15 * 204_522_253],
        [1922, 23 * 165_191_050],
        [1612, 23 * 138_547_333],
        [1388, 27 * 119_304_648],
        [1219, 16 * 104_755_300],
        [1086, 39 * 93_368_855],
    ];
    let mut x = (mul16(block_num as i32, 1877) + frame_cntr) as u32;
    if x >= 0xffff {
        x -= 0xffff;
    }
    let y = (x - 9 * ((u64::from(x) * 477_218_589) >> 32) as u32) as usize;
    let z = x
        .wrapping_mul(DIV_TBL[y][0])
        .wrapping_add(((u64::from(x) * u64::from(DIV_TBL[y][1])) >> 32) as u32) as u16;
    usize::from(z) % (1000 - block_size)
}

/// Sums `base + mul * table[value * num ..]` stage by stage into `lsps[..num]`.
fn dequant_lsps(
    lsps: &mut [f64],
    num: usize,
    values: &[usize],
    sizes: &[usize],
    table: &[u8],
    mul_q: &[f64],
    base_q: &[f64],
) {
    lsps[..num].fill(0.0);
    let mut offset = 0;
    for n in 0..values.len() {
        let row = &table[offset + values[n] * num..][..num];
        for m in 0..num {
            lsps[m] += base_q[n] + mul_q[n] * f64::from(row[m]);
        }
        offset += sizes[n] * num;
    }
}

fn dequant_lsp10i(gb: &mut Bits, lsps: &mut [f64]) -> Result<()> {
    const MUL: [f64; 4] = [
        5.2187144800e-3,
        1.4626986422e-3,
        9.6179549166e-4,
        1.1325736225e-3,
    ];
    const BASE: [f64; 4] = [
        PI * -2.15522e-1,
        PI * -6.1646e-2,
        PI * -3.3486e-2,
        PI * -5.7408e-2,
    ];
    let v = [
        gb.read(8)? as usize,
        gb.read(6)? as usize,
        gb.read(5)? as usize,
        gb.read(5)? as usize,
    ];
    dequant_lsps(lsps, 10, &v, &[256, 64, 32, 32], &t::DQ_LSP10I, &MUL, &BASE);
    Ok(())
}

fn dequant_lsp16i(gb: &mut Bits, lsps: &mut [f64]) -> Result<()> {
    const MUL: [f64; 5] = [
        3.3439586280e-3,
        6.9908173703e-4,
        3.3216608306e-3,
        1.0334960326e-3,
        3.1899104283e-3,
    ];
    const BASE: [f64; 5] = [
        PI * -1.27576e-1,
        PI * -2.4292e-2,
        PI * -1.28094e-1,
        PI * -3.2128e-2,
        PI * -1.29816e-1,
    ];
    let v = [
        gb.read(8)? as usize,
        gb.read(6)? as usize,
        gb.read(7)? as usize,
        gb.read(6)? as usize,
        gb.read(7)? as usize,
    ];
    let sizes = [256, 64, 128, 64, 128];
    dequant_lsps(lsps, 5, &v[..2], &sizes[..2], &t::DQ_LSP16I1, &MUL, &BASE);
    dequant_lsps(
        &mut lsps[5..],
        5,
        &v[2..4],
        &sizes[2..4],
        &t::DQ_LSP16I2,
        &MUL[2..],
        &BASE[2..],
    );
    dequant_lsps(
        &mut lsps[10..],
        6,
        &v[4..],
        &sizes[4..],
        &t::DQ_LSP16I3,
        &MUL[4..],
        &BASE[4..],
    );
    Ok(())
}

/// Independent LSPs of the last frame and the interpolation (`a1`) and residual (`a2`)
/// vectors of the other two.
fn dequant_lsp_residual(
    gb: &mut Bits,
    lsps: usize,
    q_mode: bool,
    i_lsps: &mut [f64],
    old: &[f64],
    a1: &mut [f64],
    a2: &mut [f64],
) -> Result<()> {
    if lsps == 10 {
        dequant_lsp10i(gb, i_lsps)?;
    } else {
        dequant_lsp16i(gb, i_lsps)?;
    }
    let interpol = gb.read(5)? as usize;
    let ipol = match (lsps, q_mode) {
        (10, false) => &t::LSP10_INTERCOEFF_A[..],
        (10, true) => &t::LSP10_INTERCOEFF_B[..],
        (_, false) => &t::LSP16_INTERCOEFF_A[..],
        (_, true) => &t::LSP16_INTERCOEFF_B[..],
    };
    let row = &ipol[interpol * 2 * lsps..][..2 * lsps];
    for n in 0..lsps {
        let delta = old[n] - i_lsps[n];
        a1[n] = f64::from(row[n]) * delta + i_lsps[n];
        a1[lsps + n] = f64::from(row[lsps + n]) * delta + i_lsps[n];
    }
    if lsps == 10 {
        const MUL: [f64; 3] = [2.5807601174e-3, 1.2354460219e-3, 1.1763821673e-3];
        const BASE: [f64; 3] = [PI * -1.07448e-1, PI * -5.2706e-2, PI * -5.1634e-2];
        let v = [
            gb.read(7)? as usize,
            gb.read(6)? as usize,
            gb.read(6)? as usize,
        ];
        dequant_lsps(a2, 20, &v, &[128, 64, 64], &t::DQ_LSP10R, &MUL, &BASE);
    } else {
        const MUL: [f64; 3] = [1.2232979501e-3, 1.4062241527e-3, 1.6114744851e-3];
        const BASE: [f64; 3] = [PI * -5.5830e-2, PI * -5.2908e-2, PI * -5.4776e-2];
        let v = [
            gb.read(7)? as usize,
            gb.read(7)? as usize,
            gb.read(7)? as usize,
        ];
        dequant_lsps(a2, 10, &v[..1], &[128], &t::DQ_LSP16R1, &MUL, &BASE);
        dequant_lsps(
            &mut a2[10..],
            10,
            &v[1..2],
            &[128],
            &t::DQ_LSP16R2,
            &MUL[1..],
            &BASE[1..],
        );
        dequant_lsps(
            &mut a2[20..],
            12,
            &v[2..],
            &[128],
            &t::DQ_LSP16R3,
            &MUL[2..],
            &BASE[2..],
        );
    }
    Ok(())
}

/// Minimum value, spacing and maximum of the LSFs, then ordering if they are out of order.
fn stabilize_lsps(lsps: &mut [f64]) {
    let num = lsps.len();
    lsps[0] = lsps[0].max(0.0015 * PI);
    for n in 1..num {
        lsps[n] = lsps[n].max(lsps[n - 1] + 0.0125 * PI);
    }
    lsps[num - 1] = lsps[num - 1].min(0.9985 * PI);
    if (1..num).any(|n| lsps[n] < lsps[n - 1]) {
        for m in 1..num {
            let tmp = lsps[m];
            let mut l = m;
            while l > 0 && lsps[l - 1] > tmp {
                lsps[l] = lsps[l - 1];
                l -= 1;
            }
            lsps[l] = tmp;
        }
    }
}

/// LSFs to LP coefficients through `cos`.
fn lsf_to_lpc(lsfs: impl Iterator<Item = f64>, lpcs: &mut [f32], order: usize) {
    let mut lsp = [0f64; MAX_LSPS];
    for (value, lsf) in lsp.iter_mut().zip(lsfs) {
        *value = lsf.cos();
    }
    celp::lsp_to_lpc(&lsp[..order], &mut lpcs[..order], order >> 1);
}

/// Decoder state that changes while decoding.
struct State {
    has_residual_lsps: bool,
    spillover_nbits: usize,
    skip_bits_next: usize,
    nb_superframes: i32,
    /// Bits of a superframe split over two packets.
    sframe_cache: Vec<u8>,
    sframe_cache_size: usize,
    cache_put: usize,

    prev_lsps: [f64; MAX_LSPS],
    last_pitch_val: i32,
    last_acb: Acb,
    pitch_diff_sh16: i32,
    silence_gain: f32,
    aw_idx_is_ext: bool,
    aw_pulse_range: i32,
    aw_n_pulses: [i32; 2],
    aw_first_pulse_off: [i32; 2],
    aw_next_pulse_off_cache: i32,
    frame_cntr: i32,
    gain_pred_err: [f32; 6],
    excitation_history: [f32; MAX_SIGNAL_HISTORY],
    synth_history: [f32; MAX_LSPS],

    postfilter_agc: f32,
    dcf_mem: [f32; 2],
    zero_exc_pf: Vec<f32>,
    denoise_filter_cache: [f32; MAX_FRAMESIZE],
    denoise_filter_cache_size: usize,
    tilted_lpcs_pf: [f32; 0x82],
    denoise_coeffs_pf: [f32; 0x82],
    synth_filter_out_buf: [f32; 0x80 + MAX_LSPS],
}

impl State {
    fn new(p: &Params) -> Self {
        let mut state = Self {
            has_residual_lsps: false,
            spillover_nbits: 0,
            skip_bits_next: 0,
            nb_superframes: 0,
            sframe_cache: vec![0; SFRAME_CACHE_MAXSIZE + 64],
            sframe_cache_size: 0,
            cache_put: 0,
            prev_lsps: [0.0; MAX_LSPS],
            last_pitch_val: 40,
            last_acb: Acb::None,
            pitch_diff_sh16: 0,
            silence_gain: 0.0,
            aw_idx_is_ext: false,
            aw_pulse_range: 0,
            aw_n_pulses: [0; 2],
            aw_first_pulse_off: [0; 2],
            aw_next_pulse_off_cache: 0,
            frame_cntr: 0,
            gain_pred_err: [0.0; 6],
            excitation_history: [0.0; MAX_SIGNAL_HISTORY],
            synth_history: [0.0; MAX_LSPS],
            postfilter_agc: 0.0,
            dcf_mem: [0.0; 2],
            zero_exc_pf: vec![0.0; MAX_SIGNAL_HISTORY + MAX_SFRAMESIZE],
            denoise_filter_cache: [0.0; MAX_FRAMESIZE],
            denoise_filter_cache_size: 0,
            tilted_lpcs_pf: [0.0; 0x82],
            denoise_coeffs_pf: [0.0; 0x82],
            synth_filter_out_buf: [0.0; 0x80 + MAX_LSPS],
        };
        state.reset_lsps(p);
        state
    }

    fn reset_lsps(&mut self, p: &Params) {
        for n in 0..p.lsps {
            self.prev_lsps[n] = PI * (n as f64 + 1.0) / (p.lsps as f64 + 1.0);
        }
    }

    /// The reference's flush: also run when a superframe overreads its data.
    fn flush(&mut self, p: &Params) {
        self.postfilter_agc = 0.0;
        self.sframe_cache_size = 0;
        self.skip_bits_next = 0;
        self.reset_lsps(p);
        self.excitation_history = [0.0; MAX_SIGNAL_HISTORY];
        self.synth_history = [0.0; MAX_LSPS];
        self.gain_pred_err = [0.0; 6];
        if p.do_apf {
            self.synth_filter_out_buf[MAX_LSPS - p.lsps..MAX_LSPS].fill(0.0);
            self.dcf_mem = [0.0; 2];
            self.zero_exc_pf[..p.history_nsamples].fill(0.0);
            self.denoise_filter_cache = [0.0; MAX_FRAMESIZE];
        }
    }

    /// Appends `count` bits read from `gb` to the spillover cache; refused, as in the
    /// reference, when the input is shorter or the cache full.
    fn copy_bits(&mut self, gb: &mut Bits, count: usize) {
        let left = gb.end as isize - gb.pos as isize;
        if left < count as isize || count > SFRAME_CACHE_MAXSIZE * 8 - self.cache_put {
            return;
        }
        for _ in 0..count {
            let bit = gb.bit().unwrap_or(0) as u8;
            let to = self.cache_put;
            if to & 7 == 0 {
                self.sframe_cache[to >> 3] = 0;
            }
            self.sframe_cache[to >> 3] |= bit << (7 - (to & 7));
            self.cache_put += 1;
        }
        // Only the bits up to the next byte boundary advance the reader.
        let align = ((left & 7) as usize).min(count);
        gb.pos -= count - align;
    }

    fn adaptive_gain_control(out: &mut [f32], input: &[f32], speech: &[f32], mem: &mut f32) {
        let alpha = 0.99f32;
        let (mut speech_energy, mut postfilter_energy) = (0f32, 0f32);
        for (s, i) in speech.iter().zip(input) {
            speech_energy += s.abs();
            postfilter_energy += i.abs();
        }
        let gain = if postfilter_energy == 0.0 {
            0.0
        } else {
            ((1.0 - f64::from(alpha)) * f64::from(speech_energy) / f64::from(postfilter_energy))
                as f32
        };
        let mut m = *mem;
        for (o, i) in out.iter_mut().zip(input) {
            m = alpha * m + gain;
            *o = i * m;
        }
        *mem = m;
    }

    /// Smooths the excitation at `at` towards the best matching history around the pitch.
    fn kalman_smoothen(&self, p: &Params, pitch: i32, at: usize, out: &mut [f32]) -> bool {
        let size = out.len();
        let input = &self.zero_exc_pf[at..at + size];
        let start = at as isize - p.min_pitch_val.max(pitch - 3) as isize;
        let end = at as isize - p.max_pitch_val.min(pitch + 3) as isize;
        let (mut optimal_gain, mut best) = (0f32, None);
        let mut ptr = start;
        loop {
            if ptr < 0 {
                break;
            }
            let hist = &self.zero_exc_pf[ptr as usize..ptr as usize + size];
            let dot = celp::dot(input, hist, size);
            if dot > optimal_gain {
                optimal_gain = dot;
                best = Some(ptr as usize);
            }
            ptr -= 1;
            if ptr < end {
                break;
            }
        }
        let Some(best) = best else {
            return false;
        };
        if optimal_gain <= 0.0 {
            return false;
        }
        let hist = &self.zero_exc_pf[best..best + size];
        let mut dot = celp::dot(hist, hist, size);
        if dot <= 0.0 {
            return false;
        }
        dot = if optimal_gain <= dot {
            (f64::from(dot) / (f64::from(dot) + 0.6 * f64::from(optimal_gain))) as f32
        } else {
            0.625
        };
        for n in 0..size {
            out[n] = hist[n] + dot * (input[n] - hist[n]);
        }
        true
    }

    fn tilt_factor(lpcs: &[f32]) -> f32 {
        let n = lpcs.len();
        let rh0 = (1.0 + f64::from(celp::dot(lpcs, lpcs, n))) as f32;
        let rh1 = lpcs[0] + celp::dot(lpcs, &lpcs[1..], n - 1);
        rh1 / rh0
    }

    /// Denoise filter coefficients (real domain) from the tilted LPCs.
    fn calc_input_response(&mut self, p: &Params, fcb: Fcb, remainder: usize) {
        let tx = &codes().transforms;
        let mut coeffs = self.denoise_coeffs_pf;
        let mut lpcs = tx.rdft(&self.tilted_lpcs_pf);
        let (mut min, mut max) = (15.0f32, -15.0f32);
        let mut log_range = |value: f32| {
            let tmp = value.log10();
            max = max.max(tmp);
            min = min.min(tmp);
            tmp
        };
        let last_coeff = log_range(lpcs[64] * lpcs[64]);
        for n in 1..64 {
            lpcs[n] = log_range(lpcs[n * 2] * lpcs[n * 2] + lpcs[n * 2 + 1] * lpcs[n * 2 + 1]);
        }
        lpcs[0] = log_range(lpcs[0] * lpcs[0]);
        let range = max - min;
        lpcs[64] = last_coeff;

        let irange = (64.0 / f64::from(range)) as f32;
        let gain_mul = (f64::from(range)
            * if fcb == Fcb::Hardcoded {
                5.0 / 13.0
            } else {
                5.0 / 14.7
            }) as f32;
        let angle_mul = (f64::from(gain_mul) * (8.0 * std::f64::consts::LN_10 / PI)) as f32;
        let row = p.denoise_strength * 64;
        for n in 0..=64 {
            let index = f64::from((max - lpcs[n]) * irange - 1.0).round_ties_even();
            let idx = (index.clamp(i64::MIN as f64, i64::MAX as f64) as i64).max(0) as usize;
            let pwr = t::DENOISE_POWER_TABLE[(row + idx).min(t::DENOISE_POWER_TABLE.len() - 1)];
            lpcs[n] = angle_mul * pwr;
            let idx = ((f64::from(pwr * gain_mul) - 0.0295) * 70.570526123)
                .clamp(0.0, f64::from(i32::MAX / 2)) as i32;
            coeffs[n] = if idx > 127 {
                t::ENERGY_TABLE[127] * 1.0331663f32.powf((idx - 127) as f32)
            } else {
                t::ENERGY_TABLE[idx as usize]
            };
        }

        // The Hilbert transform of the gains as a phase shift: DCT-I then DST-I.
        let lpcs_dct = tx.dct_i(&lpcs);
        let lpcs = tx.dst_i(&lpcs_dct);
        let at = |value: f32| (255 + (value as i32).clamp(-255, 255)) as usize;
        coeffs[0] *= tx.cos[at(lpcs[64])];
        let last_coeff = coeffs[64] * tx.cos[at(lpcs[64] - 2.0 * lpcs[63])];
        let mut n = 63;
        loop {
            let idx = at(-lpcs[64] - 2.0 * lpcs[n - 1]);
            coeffs[n * 2 + 1] = coeffs[n] * tx.sin[idx];
            coeffs[n * 2] = coeffs[n] * tx.cos[idx];
            n -= 1;
            if n == 0 {
                break;
            }
            let idx = at(lpcs[64] - 2.0 * lpcs[n - 1]);
            coeffs[n * 2 + 1] = coeffs[n] * tx.sin[idx];
            coeffs[n * 2] = coeffs[n] * tx.cos[idx];
            n -= 1;
        }
        coeffs[64] = last_coeff;

        let dst = &mut self.denoise_coeffs_pf;
        tx.irdft(&coeffs, dst);
        dst[remainder..128].fill(0.0);
        if p.denoise_tilt_corr {
            let mut tilt_mem = 0.0;
            dst[remainder - 1] = 0.0;
            let tilt = (-1.8 * f64::from(Self::tilt_factor(&dst[..remainder - 1]))) as f32;
            celp::tilt_compensation(&mut tilt_mem, tilt, &mut dst[..remainder]);
        }
        let energy = celp::dot(&dst[..remainder], &dst[..remainder], remainder);
        let sq = ((1.0 / 64.0) * f64::from((1.0 / energy).sqrt())) as f32;
        for value in &mut dst[..remainder] {
            *value *= sq;
        }
    }

    /// Wiener denoising of `synth_filter_out_buf[MAX_LSPS..][..size]` with overlap-add.
    fn wiener_denoise(&mut self, p: &Params, fcb: Fcb, size: usize, lpcs: &[f32]) {
        let tx = &codes().transforms;
        let mut remainder = 0;
        if fcb != Fcb::Silence {
            let tilted = &mut self.tilted_lpcs_pf;
            tilted[0] = 1.0;
            tilted[1..=p.lsps].copy_from_slice(&lpcs[..p.lsps]);
            tilted[p.lsps + 1..128].fill(0.0);
            let mut tilt_mem = 0.0;
            let tilt = (0.7 * f64::from(Self::tilt_factor(&lpcs[..p.lsps]))) as f32;
            celp::tilt_compensation(&mut tilt_mem, tilt, &mut tilted[..p.lsps + 2]);

            remainder = (127 - size).min(size - 1);
            self.calc_input_response(p, fcb, remainder);

            let synth_pf = &mut self.synth_filter_out_buf[MAX_LSPS..];
            synth_pf[size..128].fill(0.0);
            let mut synth_f = tx.rdft(synth_pf);
            let coeffs_f = tx.rdft(&self.denoise_coeffs_pf);
            synth_f[0] *= coeffs_f[0];
            synth_f[1] *= coeffs_f[1];
            for n in 1..=64 {
                let (v1, v2) = (synth_f[n * 2], synth_f[n * 2 + 1]);
                synth_f[n * 2] = v1 * coeffs_f[n * 2] - v2 * coeffs_f[n * 2 + 1];
                synth_f[n * 2 + 1] = v2 * coeffs_f[n * 2] + v1 * coeffs_f[n * 2 + 1];
            }
            tx.irdft(&synth_f, synth_pf);
        }

        let synth_pf = &mut self.synth_filter_out_buf[MAX_LSPS..];
        let cache = &mut self.denoise_filter_cache;
        if self.denoise_filter_cache_size > 0 {
            let lim = self.denoise_filter_cache_size.min(size);
            for n in 0..lim {
                synth_pf[n] += cache[n];
            }
            self.denoise_filter_cache_size -= lim;
            let keep = self.denoise_filter_cache_size;
            cache.copy_within(size..size + keep, 0);
        }
        if fcb != Fcb::Silence {
            let lim = remainder.min(self.denoise_filter_cache_size);
            for n in 0..lim {
                cache[n] += synth_pf[size + n];
            }
            if lim < remainder {
                cache[lim..remainder].copy_from_slice(&synth_pf[size + lim..size + remainder]);
                self.denoise_filter_cache_size = remainder;
            }
        }
    }

    /// The averaging projection postfilter of one 80-sample half frame: `synth[at..]` (with
    /// the synthesis memory before it) into `samples`, the excitation into `zero_exc_pf[pf..]`.
    #[allow(clippy::too_many_arguments)]
    fn postfilter(
        &mut self,
        p: &Params,
        synth: &[f32],
        at: usize,
        samples: &mut [f32],
        lpcs: &[f32],
        pf: usize,
        fcb: Fcb,
        pitch: i32,
    ) {
        let size = samples.len();
        let order = p.lsps;
        celp::lp_zero_synthesis(
            &mut self.zero_exc_pf[pf..pf + size],
            &lpcs[..order],
            synth,
            at,
            size,
        );
        let mut smoothed = [0f32; MAX_FRAMESIZE / 2];
        let use_smoothed =
            fcb >= Fcb::AwPulses && self.kalman_smoothen(p, pitch, pf, &mut smoothed[..size]);
        let input: Vec<f32> = if use_smoothed {
            smoothed[..size].to_vec()
        } else {
            self.zero_exc_pf[pf..pf + size].to_vec()
        };
        celp::lp_synthesis(
            &mut self.synth_filter_out_buf,
            MAX_LSPS,
            &lpcs[..order],
            &input,
            size,
        );
        self.synth_filter_out_buf
            .copy_within(MAX_LSPS + size - order..MAX_LSPS + size, MAX_LSPS - order);
        self.wiener_denoise(p, fcb, size, lpcs);
        let filtered = self.synth_filter_out_buf[MAX_LSPS..MAX_LSPS + size].to_vec();
        Self::adaptive_gain_control(
            samples,
            &filtered,
            &synth[at..at + size],
            &mut self.postfilter_agc,
        );
        if p.dc_level > 8 {
            // Float initialisers from double constants, as the reference's.
            celp::order_2_transfer(
                samples,
                &[-1.99997f64 as f32, 1.0],
                &[-1.9330735188f64 as f32, 0.93589198496f64 as f32],
                0.93980580475f64 as f32,
                &mut self.dcf_mem,
            );
        }
    }

    fn aw_parse_coords(&mut self, gb: &mut Bits, pitch: &[i32]) -> Result<()> {
        const START_OFFSET: [i32; 94] = [
            -11, -9, -7, -5, -3, -1, 1, 3, 5, 7, 9, 11, 13, 15, 18, 17, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28, 29, 30, 31, 32, 33, 35, 37, 39, 41, 43, 45, 47, 49, 51, 53, 55, 57, 59, 61,
            63, 65, 67, 69, 71, 73, 75, 77, 79, 81, 83, 85, 87, 89, 91, 93, 95, 97, 99, 101, 103,
            105, 107, 109, 111, 113, 115, 117, 119, 121, 123, 125, 127, 129, 131, 133, 135, 137,
            139, 141, 143, 145, 147, 149, 151, 153, 155, 157, 159,
        ];
        self.aw_idx_is_ext = false;
        let mut bits = gb.read(6)? as usize;
        if bits >= 54 {
            self.aw_idx_is_ext = true;
            bits += (bits - 54) * 3 + gb.read(2)? as usize;
        }
        let half = MAX_FRAMESIZE as i32 / 2;
        self.aw_pulse_range = if pitch[0].min(pitch[1]) > 32 { 24 } else { 16 };
        let mut offset = START_OFFSET[bits];
        while offset < 0 {
            offset += pitch[0];
        }
        self.aw_n_pulses[0] = (pitch[0] - 1 + half - offset) / pitch[0];
        self.aw_first_pulse_off[0] = offset - self.aw_pulse_range / 2;
        offset += self.aw_n_pulses[0] * pitch[0];
        self.aw_n_pulses[1] = (pitch[1] - 1 + MAX_FRAMESIZE as i32 - offset) / pitch[1];
        self.aw_first_pulse_off[1] = offset - (MAX_FRAMESIZE as i32 + self.aw_pulse_range) / 2;
        if START_OFFSET[bits] < half {
            while self.aw_first_pulse_off[1] - pitch[1] + self.aw_pulse_range > 0 {
                self.aw_first_pulse_off[1] -= pitch[1];
            }
            if START_OFFSET[bits] < 0 {
                while self.aw_first_pulse_off[0] - pitch[0] + self.aw_pulse_range > 0 {
                    self.aw_first_pulse_off[0] -= pitch[0];
                }
            }
        }
        Ok(())
    }

    /// The second pitch-adaptive window pulse: the `aidx`-th position not excluded by the
    /// first set. `None` when every position is excluded.
    fn aw_pulse_set2(
        &mut self,
        gb: &mut Bits,
        block: usize,
        fcb: &mut celp::Fixed,
    ) -> Result<Option<()>> {
        let lag = fcb.pitch_lag as i32;
        let half = MAX_FRAMESIZE as i32 / 2;
        // 80 positions as five 16-bit words (most significant bit first), with two words of
        // padding on each side.
        let mut mem = [0u16; 9];
        let word = |idx: i32| ((idx >> 4) + 2) as usize;
        let mut pulse_off = self.aw_first_pulse_off[block];
        if self.aw_n_pulses[block] > 0 {
            while pulse_off + self.aw_pulse_range < 1 {
                pulse_off += lag;
            }
        }
        let range = if self.aw_n_pulses[0] > 0 {
            if block == 0 {
                32
            } else {
                if self.aw_n_pulses[block] > 0 {
                    pulse_off = self.aw_next_pulse_off_cache;
                }
                8
            }
        } else {
            16
        };
        let mut pulse_start = if self.aw_n_pulses[block] > 0 {
            pulse_off - range / 2
        } else {
            0
        };
        mem[2..7].fill(0xffff);
        if self.aw_n_pulses[block] > 0 {
            let mut idx = pulse_off;
            while idx < half {
                let mut excl_range = self.aw_pulse_range;
                let mut at = word(idx);
                let first_sh = 16 - (idx & 15);
                mem[at] &= (0xffffu32 << first_sh) as u16;
                at += 1;
                excl_range -= first_sh;
                if excl_range >= 16 {
                    mem[at] = 0;
                    at += 1;
                    mem[at] &= (0xffffu32 >> (excl_range - 16)) as u16;
                } else {
                    mem[at] &= (0xffffu32 >> excl_range) as u16;
                }
                idx += lag;
            }
        }
        let aidx = gb.read(if self.aw_n_pulses[0] > 0 {
            5 - 2 * block as u32
        } else {
            4
        })?;
        let mut n = 0;
        let mut start_off = 0;
        while n <= aidx {
            let mut idx = pulse_start;
            while idx < 0 {
                idx += lag;
            }
            if idx >= half {
                let Some(w) = (0..5).find(|&w| mem[w + 2] != 0) else {
                    return Ok(None);
                };
                idx = (w as i32) * 16 + 15 - crate::log2(u32::from(mem[w + 2])) as i32;
            }
            let bit = 0x8000u16 >> (idx & 15);
            if mem[word(idx)] & bit != 0 {
                mem[word(idx)] &= !bit;
                n += 1;
                start_off = idx;
            }
            pulse_start += 1;
        }
        fcb.x[fcb.n] = start_off as usize;
        fcb.y[fcb.n] = if gb.bit()? == 1 { -1.0 } else { 1.0 };
        fcb.n += 1;
        let n = (half - start_off) % lag;
        self.aw_next_pulse_off_cache = if n != 0 { lag - n } else { 0 };
        Ok(Some(()))
    }

    fn aw_pulse_set1(&mut self, gb: &mut Bits, block: usize, fcb: &mut celp::Fixed) -> Result<()> {
        let mut val = gb.read(12 - 2 * u32::from(self.aw_idx_is_ext && block == 0))? as i32;
        if self.aw_n_pulses[block] > 0 {
            let (n_pulses, v_mask, i_mask, sh) = if self.aw_pulse_range == 24 {
                (3, 8, 7, 4)
            } else {
                (4, 4, 3, 3)
            };
            for n in (0..n_pulses).rev() {
                fcb.y[fcb.n] = if val & v_mask != 0 { -1.0 } else { 1.0 };
                let mut x = (val & i_mask) * n_pulses + n + self.aw_first_pulse_off[block];
                while x < 0 {
                    x += fcb.pitch_lag as i32;
                }
                if x < MAX_FRAMESIZE as i32 / 2 {
                    fcb.x[fcb.n] = x as usize;
                    fcb.n += 1;
                }
                val >>= sh;
            }
        } else {
            let num2 = (val & 0x1ff) >> 1;
            let (delta, idx) = if num2 < 79 {
                (1, num2 + 1)
            } else if num2 < 2 * 78 {
                (3, num2 + 1 - 77)
            } else if num2 < 3 * 77 {
                (5, num2 + 1 - 2 * 76)
            } else {
                (7, num2 + 1 - 3 * 75)
            };
            let v = if val & 0x200 != 0 { -1.0 } else { 1.0 };
            fcb.no_repeat_mask |= 3 << fcb.n;
            fcb.x[fcb.n] = (idx - delta) as usize;
            fcb.y[fcb.n] = v;
            fcb.x[fcb.n + 1] = idx as usize;
            fcb.y[fcb.n + 1] = if val & 1 != 0 { -v } else { v };
            fcb.n += 2;
        }
        Ok(())
    }

    fn synth_block_hardcoded(
        &mut self,
        gb: &mut Bits,
        block: usize,
        desc: &FrameDesc,
        excitation: &mut [f32],
    ) -> Result<()> {
        let size = excitation.len();
        let (r_idx, gain) = if desc.fcb == Fcb::Silence {
            (prng(self.frame_cntr, block, size), self.silence_gain)
        } else {
            let r_idx = gb.read(8)? as usize;
            (r_idx, t::GAIN_UNIVERSAL[gb.read(6)? as usize])
        };
        self.gain_pred_err = [0.0; 6];
        for (n, e) in excitation.iter_mut().enumerate() {
            *e = t::STD_CODEBOOK[r_idx + n] * gain;
        }
        Ok(())
    }

    /// Adaptive and fixed codebook excitation of one block at `exc[at..at + size]`.
    #[allow(clippy::too_many_arguments)]
    fn synth_block_fcb_acb(
        &mut self,
        gb: &mut Bits,
        block: usize,
        size: usize,
        block_pitch_sh2: i32,
        desc: &FrameDesc,
        exc: &mut [f32],
        at: usize,
    ) -> Result<()> {
        const GAIN_COEFF: [f32; 6] = [
            0.8169f64 as f32,
            -0.06545f64 as f32,
            0.1726f64 as f32,
            0.0185f64 as f32,
            -0.0359f64 as f32,
            0.0458f64 as f32,
        ];
        let mut pulses = [0f32; MAX_FRAMESIZE / 2];
        let mut fcb = celp::Fixed {
            pitch_lag: (block_pitch_sh2 >> 2) as usize,
            pitch_fac: 1.0,
            ..Default::default()
        };
        if desc.fcb == Fcb::AwPulses {
            self.aw_pulse_set1(gb, block, &mut fcb)?;
            if self.aw_pulse_set2(gb, block, &mut fcb)?.is_none() {
                // Conceal the block with comfort noise and skip its gain bits.
                let r_idx = prng(self.frame_cntr, block, size);
                for n in 0..size {
                    exc[at + n] = t::STD_CODEBOOK[r_idx + n] * self.silence_gain;
                }
                gb.skip(8)?;
                return Ok(());
            }
        } else {
            let offset_nbits = 5 - desc.log_n_blocks;
            fcb.no_repeat_mask = u32::MAX;
            for n in 0..5 {
                let sign = if gb.bit()? == 1 { 1.0 } else { -1.0 };
                let pos1 = gb.read(offset_nbits)? as usize;
                fcb.x[fcb.n] = n + 5 * pos1;
                fcb.y[fcb.n] = sign;
                fcb.n += 1;
                if n < desc.dbl_pulses {
                    let pos2 = gb.read(offset_nbits)? as usize;
                    fcb.x[fcb.n] = n + 5 * pos2;
                    fcb.y[fcb.n] = if pos1 < pos2 { -sign } else { sign };
                    fcb.n += 1;
                }
            }
        }
        if fcb.x[..fcb.n].iter().any(|&x| x >= size) {
            return Err(invalid("pulse position"));
        }
        fcb.add_to(&mut pulses[..size], 1.0);

        let idx = gb.read(7)? as usize;
        let fcb_gain = ((f64::from(celp::dot(&self.gain_pred_err, &GAIN_COEFF, 6)) - 5.2409161640
            + f64::from(t::GAIN_CODEBOOK_FCB[idx])) as f32)
            .exp();
        let acb_gain = t::GAIN_CODEBOOK_ACB[idx];
        let pred_err = celp::clipf(
            t::GAIN_CODEBOOK_FCB[idx],
            -2.9957322736f64 as f32,
            1.6094379124f64 as f32,
        );
        let gain_weight = 8 >> desc.log_n_blocks;
        self.gain_pred_err
            .copy_within(..6 - gain_weight, gain_weight);
        self.gain_pred_err[..gain_weight].fill(pred_err);

        if desc.acb == Acb::Asymmetric {
            let mut n = 0;
            while n < size {
                let abs_idx = (block * size + n) as i32;
                let pitch_sh16 = (self.last_pitch_val << 16) + self.pitch_diff_sh16 * abs_idx;
                let pitch = (pitch_sh16 + 0x6fff) >> 16;
                let idx_sh16 = ((pitch << 16) - pitch_sh16) * 8 + 0x58000;
                let idx = (idx_sh16 >> 16) as usize;
                let len = if self.pitch_diff_sh16 != 0 {
                    let next_idx_sh16 = if self.pitch_diff_sh16 > 0 {
                        idx_sh16 & !0xffff
                    } else {
                        (idx_sh16 + 0x10000) & !0xffff
                    };
                    ((idx_sh16 - next_idx_sh16) / self.pitch_diff_sh16 / 8)
                        .clamp(1, (size - n) as i32) as usize
                } else {
                    size
                };
                let input = (at + n).checked_sub(pitch as usize + 9);
                if pitch <= 0 || input.is_none() {
                    return Err(invalid("pitch"));
                }
                celp::interpolate(
                    exc,
                    at + n,
                    at + n - pitch as usize,
                    &t::IPOL1_COEFFS,
                    17,
                    idx,
                    9,
                    len,
                );
                n += len;
            }
        } else {
            let block_pitch = (block_pitch_sh2 >> 2) as usize;
            let frac = (block_pitch_sh2 & 3) as usize;
            if block_pitch == 0 || at < block_pitch + 8 {
                return Err(invalid("pitch"));
            }
            if frac != 0 {
                celp::interpolate(
                    exc,
                    at,
                    at - block_pitch,
                    &t::IPOL2_COEFFS,
                    4,
                    frac,
                    8,
                    size,
                );
            } else {
                for n in 0..size {
                    exc[at + n] = exc[at + n - block_pitch];
                }
            }
        }
        for n in 0..size {
            exc[at + n] = acb_gain * exc[at + n] + fcb_gain * pulses[n];
        }
        Ok(())
    }

    /// One frame (160 samples) into `samples`: excitation at `exc[exc_at..]`, synthesis at
    /// `synth[synth_at..]` (both with their history before).
    #[allow(clippy::too_many_arguments)]
    fn synth_frame(
        &mut self,
        p: &Params,
        gb: &mut Bits,
        frame_idx: usize,
        samples: &mut [f32],
        lsps: &[f64],
        prev_lsps: &[f64],
        exc: &mut [f32],
        exc_at: usize,
        synth: &mut [f32],
        synth_at: usize,
    ) -> Result<()> {
        let symbol = codes().frame_type.decode(gb)? as usize;
        let bd_idx = p.vbm_tree[symbol];
        if bd_idx < 0 {
            return Err(invalid("frame type"));
        }
        let desc = &FRAME_DESCS[bd_idx as usize];
        let block_nsamples = MAX_FRAMESIZE / desc.n_blocks;
        let mut pitch = [i32::MAX; MAX_BLOCKS];
        let mut cur_pitch_val = 0;

        if desc.acb == Acb::Asymmetric {
            let n_blocks_x2 = (desc.n_blocks << 1) as i32;
            let log_n_blocks_x2 = desc.log_n_blocks + 1;
            cur_pitch_val =
                (p.min_pitch_val + gb.read(p.pitch_nbits)? as i32).min(p.max_pitch_val - 1);
            if self.last_acb == Acb::None
                || 20 * (cur_pitch_val - self.last_pitch_val).abs()
                    > cur_pitch_val + self.last_pitch_val
            {
                self.last_pitch_val = cur_pitch_val;
            }
            for n in 0..desc.n_blocks {
                let fac = (n * 2 + 1) as i32;
                pitch[n] = (mul16(fac, cur_pitch_val)
                    + mul16(n_blocks_x2 - fac, self.last_pitch_val)
                    + desc.n_blocks as i32)
                    >> log_n_blocks_x2;
            }
            self.pitch_diff_sh16 =
                (cur_pitch_val - self.last_pitch_val) * (1 << 16) / MAX_FRAMESIZE as i32;
        }

        match desc.fcb {
            Fcb::Silence => self.silence_gain = t::GAIN_SILENCE[gb.read(8)? as usize],
            Fcb::AwPulses => self.aw_parse_coords(gb, &pitch)?,
            _ => {}
        }

        let mut last_block_pitch = 0;
        for n in 0..desc.n_blocks {
            let bl_pitch_sh2 = match desc.acb {
                Acb::Hamming => {
                    let conv = &p.block_conv_table;
                    let t1 = (conv[1] - conv[0]) << 2;
                    let t2 = (conv[2] - conv[1]) << 1;
                    let t3 = conv[3] - conv[2] + 1;
                    let mut block_pitch = if n == 0 {
                        gb.read(p.block_pitch_nbits)? as i32
                    } else {
                        last_block_pitch - p.block_delta_pitch_hrange
                            + gb.read(p.block_delta_pitch_nbits)? as i32
                    };
                    last_block_pitch = clip(
                        block_pitch,
                        p.block_delta_pitch_hrange,
                        p.block_pitch_range - p.block_delta_pitch_hrange,
                    );
                    let sh2 = if block_pitch < t1 {
                        (conv[0] << 2) + block_pitch
                    } else {
                        block_pitch -= t1;
                        if block_pitch < t2 {
                            (conv[1] << 2) + (block_pitch << 1)
                        } else {
                            block_pitch -= t2;
                            if block_pitch < t3 {
                                (conv[2] + block_pitch) << 2
                            } else {
                                conv[3] << 2
                            }
                        }
                    };
                    pitch[n] = sh2 >> 2;
                    sh2
                }
                Acb::Asymmetric => pitch[n] << 2,
                Acb::None => 0,
            };
            let at = exc_at + n * block_nsamples;
            if desc.acb == Acb::None {
                self.synth_block_hardcoded(gb, n, desc, &mut exc[at..at + block_nsamples])?;
            } else {
                self.synth_block_fcb_acb(gb, n, block_nsamples, bl_pitch_sh2, desc, exc, at)?;
            }
            let fac = ((n as f64 + 0.5) / desc.n_blocks as f64) as f32;
            let mut lpcs = [0f32; MAX_LSPS];
            lsf_to_lpc(
                (0..p.lsps).map(|m| prev_lsps[m] + f64::from(fac) * (lsps[m] - prev_lsps[m])),
                &mut lpcs,
                p.lsps,
            );
            let excitation = exc[at..at + block_nsamples].to_vec();
            celp::lp_synthesis(
                synth,
                synth_at + n * block_nsamples,
                &lpcs[..p.lsps],
                &excitation,
                block_nsamples,
            );
        }

        if p.do_apf {
            if desc.fcb >= Fcb::AwPulses && pitch[0] == i32::MAX {
                return Err(invalid("pitch"));
            }
            let pf = p.history_nsamples + MAX_FRAMESIZE * frame_idx;
            let mut lpcs = [0f32; MAX_LSPS];
            lsf_to_lpc(
                (0..p.lsps).map(|m| 0.5 * (prev_lsps[m] + lsps[m])),
                &mut lpcs,
                p.lsps,
            );
            let (first, second) = samples.split_at_mut(80);
            self.postfilter(p, synth, synth_at, first, &lpcs, pf, desc.fcb, pitch[0]);
            lsf_to_lpc(lsps[..p.lsps].iter().copied(), &mut lpcs, p.lsps);
            self.postfilter(
                p,
                synth,
                synth_at + 80,
                &mut second[..80],
                &lpcs,
                pf + 80,
                desc.fcb,
                pitch[0],
            );
        } else {
            samples[..MAX_FRAMESIZE].copy_from_slice(&synth[synth_at..synth_at + MAX_FRAMESIZE]);
        }

        self.frame_cntr += 1;
        if self.frame_cntr >= 0xffff {
            self.frame_cntr -= 0xffff;
        }
        self.last_acb = desc.acb;
        self.last_pitch_val = match desc.acb {
            Acb::None => 0,
            Acb::Asymmetric => cur_pitch_val,
            Acb::Hamming => pitch[desc.n_blocks - 1],
        };
        Ok(())
    }

    /// One superframe (up to 480 samples) from `gb`.
    fn synth_superframe(&mut self, p: &Params, gb: &mut Bits) -> Result<Vec<f32>> {
        let n_lsps = p.lsps;
        let mean = if n_lsps == 16 {
            &t::MEAN_LSF16[usize::from(p.lsp_def_mode) * 16..][..16]
        } else {
            &t::MEAN_LSF10[usize::from(p.lsp_def_mode) * 10..][..10]
        };
        let mut lsps = [[0f64; MAX_LSPS]; 3];
        let mut exc = vec![0f32; MAX_SIGNAL_HISTORY + MAX_SFRAMESIZE + 12];
        let mut synth = vec![0f32; MAX_LSPS + MAX_SFRAMESIZE];
        synth[..n_lsps].copy_from_slice(&self.synth_history[..n_lsps]);
        exc[..p.history_nsamples].copy_from_slice(&self.excitation_history[..p.history_nsamples]);

        if gb.bit()? == 0 {
            // Music superframes carry WMA Pro data, which the reference does not decode
            // either; the packet is dropped as broken rather than handed to it.
            return Err(invalid("music superframe"));
        }
        let mut n_samples = MAX_SFRAMESIZE;
        if gb.bit()? == 1 {
            n_samples = gb.read(12)? as usize;
            if n_samples > MAX_SFRAMESIZE {
                return Err(invalid("superframe length"));
            }
        }

        if self.has_residual_lsps {
            let mut prev = [0f64; MAX_LSPS];
            for n in 0..n_lsps {
                prev[n] = self.prev_lsps[n] - mean[n];
            }
            let (mut a1, mut a2) = ([0f64; MAX_LSPS * 2], [0f64; MAX_LSPS * 2]);
            dequant_lsp_residual(
                gb,
                n_lsps,
                p.lsp_q_mode,
                &mut lsps[2],
                &prev,
                &mut a1,
                &mut a2,
            )?;
            for n in 0..n_lsps {
                lsps[0][n] = mean[n] + (a1[n] - a2[n * 2]);
                lsps[1][n] = mean[n] + (a1[n_lsps + n] - a2[n * 2 + 1]);
                lsps[2][n] += mean[n];
            }
            for set in &mut lsps {
                stabilize_lsps(&mut set[..n_lsps]);
            }
        }

        let mut samples = vec![0f32; MAX_SFRAMESIZE];
        for n in 0..3 {
            if !self.has_residual_lsps {
                if n_lsps == 10 {
                    dequant_lsp10i(gb, &mut lsps[n])?;
                } else {
                    dequant_lsp16i(gb, &mut lsps[n])?;
                }
                for m in 0..n_lsps {
                    lsps[n][m] += mean[m];
                }
                stabilize_lsps(&mut lsps[n][..n_lsps]);
            }
            let prev = if n == 0 { self.prev_lsps } else { lsps[n - 1] };
            self.synth_frame(
                p,
                gb,
                n,
                &mut samples[n * MAX_FRAMESIZE..(n + 1) * MAX_FRAMESIZE],
                &lsps[n],
                &prev,
                &mut exc,
                p.history_nsamples + n * MAX_FRAMESIZE,
                &mut synth,
                n_lsps + n * MAX_FRAMESIZE,
            )?;
        }

        if gb.bit()? == 1 {
            let res = gb.read(4)? as usize;
            gb.skip(10 * (res + 1))?;
        }
        if gb.pos > gb.end {
            self.flush(p);
            return Err(invalid("superframe overreads its packet"));
        }

        self.prev_lsps[..n_lsps].copy_from_slice(&lsps[2][..n_lsps]);
        self.synth_history[..n_lsps]
            .copy_from_slice(&synth[MAX_SFRAMESIZE..MAX_SFRAMESIZE + n_lsps]);
        self.excitation_history[..p.history_nsamples]
            .copy_from_slice(&exc[MAX_SFRAMESIZE..MAX_SFRAMESIZE + p.history_nsamples]);
        if p.do_apf {
            self.zero_exc_pf
                .copy_within(MAX_SFRAMESIZE..MAX_SFRAMESIZE + p.history_nsamples, 0);
        }
        samples.truncate(n_samples);
        Ok(samples)
    }

    fn parse_packet_header(&mut self, p: &Params, gb: &mut Bits) -> Result<i32> {
        let left = |gb: &Bits| gb.end as isize - gb.pos as isize;
        gb.skip(4)?;
        self.has_residual_lsps = gb.bit()? == 1;
        let mut n_superframes = 0i32;
        loop {
            if left(gb) < 6 + p.spillover_bitsize as isize {
                return Err(invalid("packet header"));
            }
            let res = gb.read(6)?;
            n_superframes += res as i32;
            if res != 0x3f {
                break;
            }
        }
        self.spillover_nbits = gb.read(p.spillover_bitsize)? as usize;
        if left(gb) < 0 {
            return Err(invalid("packet header"));
        }
        Ok(n_superframes)
    }

    /// A superframe from the spillover cache.
    fn synth_cached(&mut self, p: &Params) -> Result<Vec<f32>> {
        let cache = self.sframe_cache.clone();
        let mut gb = Bits::lenient(&cache, self.sframe_cache_size);
        self.sframe_cache_size = 0;
        self.synth_superframe(p, &mut gb)
    }

    /// One call of the reference's packet decoder on the unconsumed rest of a packet (empty
    /// for the end-of-stream drain). Returns the superframe it produced and the bytes used.
    fn decode_call(&mut self, p: &Params, pkt: &[u8]) -> (Option<Vec<f32>>, Result<usize>) {
        let ba = p.block_align;
        // The reference caps the call at one block by subtracting whole blocks.
        let size = if pkt.is_empty() {
            0
        } else {
            (pkt.len() - 1) % ba + 1
        };
        let mut gb = Bits::lenient(pkt, size * 8);
        if size % ba == 0 {
            if size == 0 {
                self.spillover_nbits = 0;
                self.nb_superframes = 0;
            } else {
                match self.parse_packet_header(p, &mut gb) {
                    Ok(n) => self.nb_superframes = n,
                    Err(error) => return (None, Err(error)),
                }
            }
            if self.sframe_cache_size > 0 {
                let cnt = gb.pos;
                if cnt + self.spillover_nbits > pkt.len() * 8 {
                    self.spillover_nbits = pkt.len() * 8 - cnt;
                }
                self.copy_bits(&mut gb, self.spillover_nbits);
                self.sframe_cache_size += self.spillover_nbits;
                if let Ok(samples) = self.synth_cached(p) {
                    let cnt = cnt + self.spillover_nbits;
                    self.skip_bits_next = cnt & 7;
                    return (Some(samples), Ok(cnt >> 3));
                }
                // The reference's resynchronisation skips from where the copy left off.
                let skip = self.spillover_nbits + gb.pos - cnt;
                let _ = gb.skip(skip);
            } else if self.spillover_nbits > 0 {
                let _ = gb.skip(self.spillover_nbits);
            }
        } else if self.skip_bits_next > 0 {
            let _ = gb.skip(self.skip_bits_next);
        }

        self.sframe_cache_size = 0;
        self.skip_bits_next = 0;
        let pos = gb.end as isize - gb.pos as isize;
        let count = self.nb_superframes;
        self.nb_superframes -= 1;
        if count == 0 {
            return (None, Ok(size));
        }
        if self.nb_superframes > 0 {
            return match self.synth_superframe(p, &mut gb) {
                Ok(samples) => {
                    let cnt = gb.pos;
                    self.skip_bits_next = cnt & 7;
                    (Some(samples), Ok(cnt >> 3))
                }
                Err(error) => (None, Err(error)),
            };
        }
        if pos > 0 {
            self.sframe_cache_size = pos as usize;
            self.cache_put = 0;
            self.copy_bits(&mut gb, pos as usize);
        }
        (None, Ok(size))
    }

    /// Decodes a packet; superframes decoded before an error are kept. Returns whether the
    /// first one came from the packet's first call.
    fn decode_packet(
        &mut self,
        p: &Params,
        data: &[u8],
        frames: &mut Vec<Vec<f32>>,
    ) -> (bool, Result<()>) {
        let mut timed = false;
        let mut consumed = 0;
        let mut calls = 0;
        while consumed < data.len() {
            let (frame, result) = self.decode_call(p, &data[consumed..]);
            if let Some(frame) = frame {
                timed |= calls == 0;
                frames.push(frame);
            }
            match result {
                Ok(bytes) => consumed += bytes,
                Err(error) => return (timed, Err(error)),
            }
            calls += 1;
            if calls > MAX_CALLS_PER_PACKET {
                return (timed, Err(invalid("packet does not advance")));
            }
        }
        (timed, Ok(()))
    }
}

/// Streaming WMA Voice decoder: mono float samples, one [`AudioFrame`] per packet.
pub struct Decoder {
    params: Params,
    state: State,
    time_base: Rational,
    /// The last timestamp taken from a packet and the samples output since.
    timeline: Option<(i64, usize)>,
    pending: VecDeque<AudioFrame>,
    drained: bool,
}

impl Decoder {
    /// Builds a decoder for a `wmavoice` stream; `block_align` is the container's packet
    /// size, which is required.
    pub fn new(stream: &StreamInfo, block_align: u32) -> Result<Self> {
        if !is_wma_voice(&stream.codec) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not WMA Voice",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        let params = Params::new(stream, block_align)?;
        let state = State::new(&params);
        Ok(Self {
            params,
            state,
            time_base: stream.time_base,
            timeline: None,
            pending: VecDeque::new(),
            drained: false,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.params.sample_rate
    }

    /// Whether the stream uses the postfilter, whose output matches FFmpeg's only to a
    /// tolerance.
    pub fn has_postfilter(&self) -> bool {
        self.params.do_apf
    }

    /// Decodes one packet, appending its samples to `out`. On error the superframes decoded
    /// before it are still appended, as the reference outputs them.
    pub fn decode_packet(&mut self, data: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let mut frames = Vec::new();
        let (_, result) = self.state.decode_packet(&self.params, data, &mut frames);
        out.extend(frames.concat());
        result
    }

    /// The superframe left in the spillover cache at the end of the stream, if it is
    /// complete; empty after the first call.
    pub fn drain(&mut self) -> Vec<f32> {
        if std::mem::replace(&mut self.drained, true) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for _ in 0..2 {
            match self.state.decode_call(&self.params, &[]) {
                (Some(samples), _) => out.extend(samples),
                (None, _) => break,
            }
        }
        out
    }

    fn push(&mut self, pts: Option<i64>, timed: bool, samples: Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        let (base, done) = match (self.timeline, pts) {
            (_, Some(pts)) if timed => (pts, 0),
            (Some(timeline), _) => timeline,
            (None, pts) => (pts.unwrap_or(0), 0),
        };
        let pts = base.saturating_add(self.duration(done));
        self.timeline = Some((base, done + samples.len()));
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.params.sample_rate,
            channels: 1,
            samples,
        });
    }

    /// Queues the superframe left in the spillover cache at the end of the stream, once.
    pub fn finish(&mut self) {
        let samples = self.drain();
        self.push(None, false, samples);
    }

    fn duration(&self, samples: usize) -> i64 {
        let ticks = samples as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.params.sample_rate));
        ticks.clamp(0, i128::from(i64::MAX)) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let mut frames = Vec::new();
        let (timed, result) = self
            .state
            .decode_packet(&self.params, &packet.data, &mut frames);
        let mut samples = frames.concat();
        if samples.iter().any(|s| !s.is_finite()) {
            samples.clear();
            self.state.flush(&self.params);
        }
        self.push(packet.pts, timed, samples);
        result
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.timeline = None;
        self.drained = false;
        self.state.flush(&self.params);
    }
}
